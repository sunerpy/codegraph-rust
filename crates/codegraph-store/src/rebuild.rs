//! Explicit, fallible finalization of a destructive v2 full rebuild.
//!
//! Frozen plan `upstream-v1.5-portable-fixes.md` lines 548-556: under ONE
//! retained exclusive [`IndexLease`], a destructive rebuild
//!
//! 1. for explicit init only, normalizes an all-`OwnerMismatch` copied namespace
//!    to `Missing` by removing those unusable slots under the retained lease,
//! 2. classifies the namespace and takes its write authorization,
//! 3. publishes `phase=building` BEFORE deleting or mutating the database,
//! 4. removes only the v2 `codegraph.db`, `-wal`, and `-shm`,
//! 5. rebuilds into a fresh state-gated writer database, and
//! 6. finalizes: restore default pragmas -> final checkpoint + compaction ->
//!    stamp extraction version and a new namespace binding -> checkpoint both
//!    into the main database -> close the final SQLite connection.
//!
//! Only after every one of those steps succeeded may the rebuild atomically
//! publish `phase=current`, naming that binding; it then removes a tombstone
//! only for an explicit, successful `init`. Because nothing else removes it,
//! every other rebuild (a reindex, an automatic initialization, the migration a
//! sync escalates to) refuses a namespace holding the tombstone before step 3:
//! it would publish Current under a tombstone, which no read accepts. Any
//! earlier fault leaves the namespace `Building` (or `Missing`, before the
//! first publication), fail-closed and unreadable. The handle's `Drop` is
//! emergency best-effort only: it can never publish `Current`, because no
//! publication call exists on that path.
//!
//! An automatic initialization (the `init` an MCP session starts when the user
//! turned it on) begins with [`begin_auto_init_rebuild`], which first checks,
//! under the lease, that its folder is still the one the session checked. It
//! goes past step 2 only for a namespace classified `Missing`.
//! Another process may have built the namespace since the session looked: a
//! `Current` one, corroborated the way an incremental sync corroborates it, is
//! reported as [`RebuildError::AlreadyCurrent`] and left as it is, and every
//! other state is refused with its own error before step 3.

use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Instant;

use codegraph_core::IndexPaths;
use thiserror::Error;

use crate::connection::{
    Store, StoreError, StoreWriteOpen, StoreWritePurpose, database_sidecar_path,
    first_existing_database_artifact,
};
use crate::index_state_publisher::publish_rebuilt_current;
use crate::migrations::CURRENT_SCHEMA_VERSION;
use crate::schema_probe::ProbedSchema;
use crate::{
    CorruptReason, IndexLease, IndexLeaseError, IndexLeaseValidationError, SlotOutcome, StatePhase,
    StatePublishError, classify, publish_index_state,
};

/// Which lifecycle command is performing the destructive rebuild.
///
/// The distinction is narrow and load-bearing: only an explicit, fully
/// successful `init` may remove an existing tombstone, so only an explicit
/// `init` may rebuild while one exists. An automatic initialization builds
/// only a namespace that is still missing once its lease is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildKind {
    /// `codegraph init` — an explicit initialization/recovery rebuild.
    ExplicitInit,
    /// `codegraph index` / forced migration — an ordinary destructive rebuild.
    Reindex,
    /// The `codegraph init` an MCP session starts when automatic
    /// initialization is on. Like a reindex, it refuses the tombstone and an
    /// uninitialized namespace and never removes another owner's state slots.
    /// Beyond that it builds only a `Missing` namespace, reports a corroborated
    /// `Current` one as [`RebuildError::AlreadyCurrent`], and refuses every
    /// other state, all before any byte changes.
    AutoInit,
}

/// Deterministic finalization boundaries. Private: production always uses the
/// no-op injector, while unit tests inject a fault after (or immediately before)
/// each named boundary without any sleep or polling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RebuildCheckpoint {
    BeforeWriteAuthorization,
    BuildingPublished,
    BeforeDatabaseRemoval,
    DatabaseRemoved,
    BeforePragmasRestored,
    PragmasRestored,
    BeforeCompaction,
    Compacted,
    BeforeVersionStamp,
    VersionStamped,
    BeforeStampCheckpoint,
    StampCheckpointed,
    BeforeConnectionClose,
    ConnectionClosed,
    BeforeCurrentPublication,
    CurrentPublished,
    BeforeTombstoneRemoval,
    AfterTombstoneRemoval,
}

impl RebuildCheckpoint {
    fn label(self) -> &'static str {
        match self {
            Self::BeforeWriteAuthorization => "classify for full-rebuild authorization",
            Self::BuildingPublished => "publish phase=building",
            Self::BeforeDatabaseRemoval => "prepare database artifact removal",
            Self::DatabaseRemoved => "remove database files",
            Self::BeforePragmasRestored => "prepare default pragma restoration",
            Self::PragmasRestored => "restore default pragmas",
            Self::BeforeCompaction => "prepare database checkpoint and compaction",
            Self::Compacted => "checkpoint and compact the database",
            Self::BeforeVersionStamp => "prepare extraction-version stamp",
            Self::VersionStamped => "stamp the extraction version",
            Self::BeforeStampCheckpoint => "prepare extraction-stamp checkpoint",
            Self::StampCheckpointed => "checkpoint the extraction stamp into the main database",
            Self::BeforeConnectionClose => "prepare final SQLite connection close",
            Self::ConnectionClosed => "close the final SQLite connection",
            Self::BeforeCurrentPublication => "prepare phase=current publication",
            Self::CurrentPublished => "publish phase=current",
            Self::BeforeTombstoneRemoval => "prepare uninitialized tombstone removal",
            Self::AfterTombstoneRemoval => "after removing the uninitialized tombstone",
        }
    }
}

trait RebuildFault {
    fn at(&mut self, checkpoint: RebuildCheckpoint) -> io::Result<()>;

    fn remove_tombstone(&mut self, path: &std::path::Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }
}

struct NoFault;

impl RebuildFault for NoFault {
    fn at(&mut self, _checkpoint: RebuildCheckpoint) -> io::Result<()> {
        Ok(())
    }
}

/// Typed failures of a destructive rebuild's lease, state, or finalization work.
#[derive(Debug, Error)]
pub enum RebuildError {
    /// The single outer exclusive lease could not be acquired or created.
    #[error(transparent)]
    Lease(#[from] IndexLeaseError),
    /// The retained capability stopped authorizing this namespace.
    #[error(transparent)]
    LeaseValidation(#[from] IndexLeaseValidationError),
    /// The state-gated store layer refused the rebuild.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A state-slot publication failed.
    #[error(transparent)]
    Publish(#[from] StatePublishError),
    /// The current root could not be inspected before lease selection.
    #[error("cannot inspect index root {path}: {source}")]
    InspectRoot {
        /// Resolved current root.
        path: PathBuf,
        /// Operating-system error.
        source: io::Error,
    },
    /// A lockless namespace stopped classifying Missing before takeover held its lock.
    #[error(
        "lockless index takeover at {path} no longer classifies missing after acquiring the permanent lock; found {status}"
    )]
    LocklessTakeoverStateChanged {
        /// Resolved current root.
        path: PathBuf,
        /// Classification observed while holding the newly created permanent lock.
        status: crate::ExtractionStatus,
    },
    /// A database artifact could not be removed under the lease.
    #[error("cannot remove database artifact {path}: {source}")]
    RemoveDatabase {
        /// Exact artifact path.
        path: PathBuf,
        /// Operating-system error.
        source: io::Error,
    },
    /// An identity-mismatched state slot could not be removed under the lease.
    #[error("cannot remove identity-mismatched index state slot {path}: {source}")]
    RemoveStateSlot {
        /// Exact fixed-slot path.
        path: PathBuf,
        /// Operating-system error.
        source: io::Error,
    },
    /// An interrupted-uninit namespace was reached by an ordinary reindex.
    #[error(
        "index namespace {path} was left uninitialized; only an explicit `init` may rebuild it"
    )]
    UninitializedRequiresExplicitInit {
        /// Resolved current root.
        path: PathBuf,
    },
    /// A rebuild other than an explicit init reached a namespace that still
    /// holds the uninitialized tombstone, which only an explicit init removes.
    #[error(
        "index namespace {path} holds the uninitialized tombstone; only an explicit `init` may rebuild it"
    )]
    TombstoneRequiresExplicitInit {
        /// Resolved current root.
        path: PathBuf,
    },
    /// An automatic initialization found the namespace built: another process
    /// finished it after the session looked. Nothing was changed.
    #[error("index namespace {path} is already current")]
    AlreadyCurrent {
        /// Resolved current root.
        path: PathBuf,
    },
    /// An automatic initialization reached a namespace that is neither missing
    /// nor current. Nothing was changed.
    #[error(
        "automatic initialization builds only a missing index; index namespace {path} is {status}"
    )]
    AutoInitRequiresMissing {
        /// Resolved current root.
        path: PathBuf,
        /// The classification accepted under the held lease.
        status: crate::ExtractionStatus,
    },
    /// An automatic initialization reached a folder other than the one the
    /// MCP session checked before it started the build: the folder it was
    /// given was replaced, or now resolves elsewhere. No database or index
    /// state was written.
    #[error(
        "{} is not the folder the MCP session checked, so automatic initialization builds no index there",
        codegraph_core::display::escape_path(.path)
    )]
    NotTheCheckedProject {
        /// The folder the build reached: the canonical folder its path leads
        /// to now, or the one it resolved when the path no longer resolves.
        path: PathBuf,
    },
    /// The tombstone path could not be inspected under the lease.
    #[error("cannot inspect the uninitialized tombstone {path}: {source}")]
    InspectTombstone {
        /// Tombstone path.
        path: PathBuf,
        /// Operating-system error.
        source: io::Error,
    },
    /// The tombstone could not be removed after a successful explicit init.
    #[error("cannot remove the uninitialized tombstone {path}: {source}")]
    RemoveTombstone {
        /// Tombstone path.
        path: PathBuf,
        /// Operating-system error.
        source: io::Error,
    },
    /// A SQLite finalization statement failed.
    #[error("cannot {step} for {path}: {source}")]
    Finalize {
        /// Stable finalization-step description.
        step: &'static str,
        /// Database path.
        path: PathBuf,
        /// SQLite error.
        source: rusqlite::Error,
    },
    /// A deterministic test fault interrupted the rebuild at a named boundary.
    #[error("interrupted rebuild at {step}: {source}")]
    Interrupted {
        /// Stable boundary description.
        step: &'static str,
        /// Injected error.
        source: io::Error,
    },
}

/// One destructive rebuild in progress: `phase=building` is already published and
/// the previous database is already removed. The exclusive lease acquired before
/// classification is retained here for the whole rebuild, including
/// finalization, connection close, and the final `phase=current` publication.
///
/// Dropping this unopened handle deliberately performs NO publication: the
/// namespace stays `phase=building`, unreadable and fail-closed, and a rerun
/// rebuilds it from scratch. Once [`FullRebuild::open_store`] consumes it, the
/// resulting [`ActiveFullRebuild`] owns the unique writer and its emergency
/// best-effort, publication-free cleanup.
#[derive(Debug)]
pub struct FullRebuild {
    paths: IndexPaths,
    lease: IndexLease,
    kind: RebuildKind,
    // Retains the state-gated write authorization (and its own lease clone) for
    // the rebuild's whole lifetime so the capability cannot be re-derived.
    _authorization: crate::connection::StoreWriteAuthorization,
}

/// The unique final SQLite writer opened by one [`FullRebuild`]. The writer is
/// owned by this typestate and cannot be supplied by a caller to [`Self::finish`],
/// so finalization is necessarily tied to the exact path, lease, authorization,
/// and connection opened by the rebuild capability.
#[derive(Debug)]
pub struct ActiveFullRebuild {
    paths: IndexPaths,
    lease: IndexLease,
    kind: RebuildKind,
    _authorization: crate::connection::StoreWriteAuthorization,
    store: Option<Store>,
}

/// Acquire the single outer exclusive lease, optionally normalize an explicit
/// init's all-`OwnerMismatch` slots to `Missing`, classify under that same lease,
/// publish `phase=building`, and remove the previous database files. An
/// automatic initialization returns after classification unless it found
/// `Missing` (see [`RebuildKind::AutoInit`]).
pub fn begin_full_rebuild(
    paths: &IndexPaths,
    kind: RebuildKind,
    deadline: Instant,
    cancelled: impl FnMut() -> bool,
) -> Result<FullRebuild, RebuildError> {
    begin_full_rebuild_with(paths, kind, deadline, cancelled, &mut NoFault)
}

/// [`begin_full_rebuild`] of an automatic initialization
/// ([`RebuildKind::AutoInit`]) of the folder an MCP session checked, whose
/// [`IndexPaths::project_identity`] is `checked`. `codegraph_dir` is the
/// `CODEGRAPH_DIR` that `paths` were resolved with.
///
/// Before the outer exclusive lease is taken, and again once it is held,
/// before anything else under it is read or written, the folder `paths` name
/// is resolved again: unless that gives `paths` once more and `paths` carry
/// the checked identity, the rebuild ends with
/// [`RebuildError::NotTheCheckedProject`] and writes no database and no state.
/// Taking the lease of a missing namespace, or of an existing index directory
/// with no lock and no state, opens the folder and creates the new index
/// directory, or adds the lock, only in the folder `paths` were resolved for,
/// compared by the open folder's identity before anything is created; when
/// the folder opened is another one, the rebuild ends with the same error.
/// Refused before the lease or while taking it, it creates nothing; refused
/// under it, what taking the lease created (a new index directory with its
/// lock and `.gitignore`, or the lock it added to an existing index directory
/// without one, in the folder `paths` were resolved for) stays.
pub fn begin_auto_init_rebuild(
    paths: &IndexPaths,
    checked: &str,
    codegraph_dir: Option<&str>,
    deadline: Instant,
    cancelled: impl FnMut() -> bool,
) -> Result<FullRebuild, RebuildError> {
    let checked = CheckedProject {
        identity: checked,
        codegraph_dir,
    };
    begin_checked_full_rebuild(
        paths,
        RebuildKind::AutoInit,
        Some(checked),
        deadline,
        cancelled,
        &mut NoFault,
    )
}

/// The folder an MCP session checked before it started an automatic
/// initialization, as the build resolved it.
#[derive(Debug, Clone, Copy)]
struct CheckedProject<'a> {
    /// The checked folder's [`IndexPaths::project_identity`].
    identity: &'a str,
    /// The `CODEGRAPH_DIR` the build resolved its paths with.
    codegraph_dir: Option<&'a str>,
}

impl CheckedProject<'_> {
    /// Refuse `paths` unless they carry the checked identity and resolving
    /// their folder again gives the same paths: a folder replaced since the
    /// paths were resolved, by a link to another one for instance, resolves
    /// to the other folder now. The error names the folder the path leads
    /// to now, or the one `paths` name when it no longer resolves.
    fn refuse_unless_named_by(&self, paths: &IndexPaths) -> Result<(), RebuildError> {
        match IndexPaths::resolve(paths.project(), self.codegraph_dir) {
            Ok(again) if again == *paths && paths.project_identity() == self.identity => Ok(()),
            Ok(again) => Err(RebuildError::NotTheCheckedProject {
                path: again.project().to_path_buf(),
            }),
            Err(_) => Err(RebuildError::NotTheCheckedProject {
                path: paths.project().to_path_buf(),
            }),
        }
    }
}

/// The lease of an automatic initialization that found the project folder
/// replaced before it created a new namespace, or the lock of a lockless one
/// ([`IndexLeaseError::ProjectReplaced`]), ends the rebuild as a folder other
/// than the checked one does: with [`RebuildError::NotTheCheckedProject`],
/// naming the folder the path leads to now, or the one `paths` name when it
/// no longer resolves. Every other error, and this one for the other kinds,
/// is returned as it is.
fn replaced_folder_refusal(
    error: RebuildError,
    paths: &IndexPaths,
    kind: RebuildKind,
) -> RebuildError {
    match error {
        RebuildError::Lease(IndexLeaseError::ProjectReplaced { .. })
            if kind == RebuildKind::AutoInit =>
        {
            RebuildError::NotTheCheckedProject {
                path: paths
                    .project()
                    .canonicalize()
                    .unwrap_or_else(|_| paths.project().to_path_buf()),
            }
        }
        other => other,
    }
}

fn begin_full_rebuild_with(
    paths: &IndexPaths,
    kind: RebuildKind,
    deadline: Instant,
    cancelled: impl FnMut() -> bool,
    fault: &mut impl RebuildFault,
) -> Result<FullRebuild, RebuildError> {
    begin_checked_full_rebuild(paths, kind, None, deadline, cancelled, fault)
}

fn begin_checked_full_rebuild(
    paths: &IndexPaths,
    kind: RebuildKind,
    checked: Option<CheckedProject<'_>>,
    deadline: Instant,
    cancelled: impl FnMut() -> bool,
    fault: &mut impl RebuildFault,
) -> Result<FullRebuild, RebuildError> {
    // Before the lease is taken, so that a folder replaced since `paths` were
    // resolved gets no index directory, lock or `.gitignore` from it, and
    // again first under the lease, before anything of the namespace is read.
    // A folder replaced in between is refused by the lease itself, before it
    // creates a new namespace or the lock of a lockless one.
    if let Some(checked) = checked {
        checked.refuse_unless_named_by(paths)?;
    }
    let lease = acquire_outer_exclusive(paths, kind, deadline, cancelled)
        .map_err(|error| replaced_folder_refusal(error, paths, kind))?;
    if let Some(checked) = checked {
        checked.refuse_unless_named_by(paths)?;
    }
    // Before any byte changes, including an explicit init's removal of a
    // copied project's state slots (OD-19).
    refuse_newer_schema_database(paths, &lease)?;
    checkpoint(fault, RebuildCheckpoint::BeforeWriteAuthorization)?;
    if kind == RebuildKind::ExplicitInit {
        remove_owner_mismatched_state_slots(paths, &lease)?;
    }
    // Classification happens through the state gate under the already-held
    // exclusive capability. Future and every Corrupt shape except the explicit
    // init normalization above are refused before any byte changes.
    let authorized = match kind {
        RebuildKind::ExplicitInit => Store::open_for_explicit_init_rebuild(paths, lease.clone())?,
        RebuildKind::Reindex => {
            Store::open_for_write(paths, lease.clone(), StoreWritePurpose::FullRebuild)?
        }
        RebuildKind::AutoInit => Store::open_for_auto_init_rebuild(paths, lease.clone())?,
    };
    let authorization = match authorized {
        StoreWriteOpen::FullRebuildRequired(authorization) => authorization,
        other => {
            unreachable!("FullRebuild purpose always yields FullRebuildRequired, got {other:?}")
        }
    };
    // Authorization's status is the accepted classification performed while the
    // exclusive lease was held. Never consult a precheck and then trust a second
    // classification: that would create a classification/authorization TOCTOU.
    if authorization.status() == &crate::ExtractionStatus::Uninitialized
        && kind != RebuildKind::ExplicitInit
    {
        return Err(RebuildError::UninitializedRequiresExplicitInit {
            path: paths.current_root().to_path_buf(),
        });
    }
    if kind != RebuildKind::ExplicitInit {
        refuse_tombstoned_namespace(paths, &lease)?;
    }
    if kind == RebuildKind::AutoInit {
        refuse_auto_init_unless_missing(paths, authorization.status())?;
    }

    begin_from_authorization(paths, lease, kind, authorization, fault)
}

/// An automatic initialization builds only a namespace the gate under its
/// lease classified `Missing`. A `Current` one, which that gate already
/// corroborated, is another process's finished build: it is reported, not
/// rebuilt. Every other state is refused before `phase=building` is published.
fn refuse_auto_init_unless_missing(
    paths: &IndexPaths,
    status: &crate::ExtractionStatus,
) -> Result<(), RebuildError> {
    let path = paths.current_root().to_path_buf();
    match status {
        crate::ExtractionStatus::Missing => Ok(()),
        crate::ExtractionStatus::Current => Err(RebuildError::AlreadyCurrent { path }),
        other => Err(RebuildError::AutoInitRequiresMissing {
            path,
            status: other.clone(),
        }),
    }
}

/// The residue beside `Missing` state that the gate under the lease refuses
/// for an automatic initialization: a database file or sidecar an explicit
/// `init` would replace, and the tombstone only an explicit `init` removes.
/// Checked before a lockless takeover creates the permanent lock, so this
/// refusal changes nothing; the gate checks both again under the lease.
fn refuse_auto_init_residue(paths: &IndexPaths) -> Result<(), RebuildError> {
    if let Some(path) = first_existing_database_artifact(paths)? {
        return Err(StoreError::MissingStateWithDatabase { path }.into());
    }
    refuse_tombstone(paths)
}

/// Refuse, before a migration reads anything of the project, a namespace the
/// rebuild `authorization` leads to would refuse: one that holds the uninit
/// tombstone, which only an explicit `init` removes. This is the read-only
/// check [`resume_full_rebuild`] runs again under the same retained exclusive
/// lease before it publishes `phase=building`, so a sync, a watcher or a
/// catch-up that must not rebuild holds the lease for this check alone, not for
/// git and a scan of the project first. Nothing is created or written.
pub fn refuse_tombstoned_before_rebuild(
    paths: &IndexPaths,
    authorization: &crate::connection::StoreWriteAuthorization,
) -> Result<(), RebuildError> {
    refuse_tombstoned_namespace(paths, &authorization.lease)
}

/// Refuse a rebuild other than an explicit `init` while the uninit tombstone
/// exists, in any form: only an explicit `init` removes it, so any other
/// rebuild would publish Current under it, which no read accepts. Runs under
/// the retained exclusive lease, before `phase=building` is published.
fn refuse_tombstoned_namespace(paths: &IndexPaths, lease: &IndexLease) -> Result<(), RebuildError> {
    lease.validate_exclusive(paths)?;
    refuse_tombstone(paths)
}

/// The tombstone check itself; it creates and writes nothing.
fn refuse_tombstone(paths: &IndexPaths) -> Result<(), RebuildError> {
    let path = paths.tombstone();
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(RebuildError::TombstoneRequiresExplicitInit {
            path: paths.current_root().to_path_buf(),
        }),
        Err(source) => Err(RebuildError::InspectTombstone { path, source }),
    }
}

/// Refuse to replace a database a newer codegraph wrote (OD-19), deciding from
/// the version its next opener would read, its committed write-ahead log
/// included, without creating or writing any file. Runs under the retained
/// exclusive lease, before anything is removed or published.
fn refuse_newer_schema_database(
    paths: &IndexPaths,
    lease: &IndexLease,
) -> Result<(), RebuildError> {
    lease.validate_exclusive(paths)?;
    newer_schema_check(paths)
}

/// Refuse, before a migration reads anything of the project, a database the
/// rebuild `authorization` leads to would refuse to replace: one a newer
/// codegraph wrote (OD-19). This is the read-only check [`resume_full_rebuild`]
/// runs again under the same retained exclusive lease before it publishes
/// `phase=building`, so a sync, or a daemon's upgrade, that must not rebuild
/// runs neither git nor its scan of the project first. Nothing is created or
/// written.
pub fn refuse_newer_schema_before_rebuild(
    paths: &IndexPaths,
    authorization: &crate::connection::StoreWriteAuthorization,
) -> Result<(), RebuildError> {
    refuse_newer_schema_database(paths, &authorization.lease)
}

/// The check itself. A file that is not a SQLite database is no index any
/// codegraph wrote, so a rebuild replaces it as before; a database whose version
/// cannot be read is refused.
fn newer_schema_check(paths: &IndexPaths) -> Result<(), RebuildError> {
    let db = paths.current_db();
    match crate::schema_probe::probe_schema_version(&db) {
        Ok(ProbedSchema::Absent | ProbedSchema::NotSqlite) => Ok(()),
        Ok(ProbedSchema::Version(found)) if found > CURRENT_SCHEMA_VERSION => {
            // `uninit --force` is offered only where it would succeed.
            let discard_with_uninit =
                crate::connection::uninit_would_discard(paths, classify(paths).status());
            Err(RebuildError::Store(StoreError::FutureSchema {
                path: db,
                found,
                supported: CURRENT_SCHEMA_VERSION,
                discard_with_uninit,
            }))
        }
        Ok(ProbedSchema::Version(_)) => Ok(()),
        Err(source) => Err(RebuildError::Store(StoreError::ReadSchemaVersion {
            path: db,
            source,
        })),
    }
}

/// Normalize only the copied/moved-project shape: every PRESENT fixed slot must
/// independently be an [`CorruptReason::OwnerMismatch`]. A mixed namespace is
/// genuine damage and remains untouched for the ordinary state gate to refuse.
fn remove_owner_mismatched_state_slots(
    paths: &IndexPaths,
    lease: &IndexLease,
) -> Result<(), RebuildError> {
    let classification = classify(paths);
    if !matches!(
        classification.status(),
        crate::ExtractionStatus::Corrupt {
            reason: CorruptReason::OwnerMismatch { .. }
        }
    ) {
        return Ok(());
    }

    let mut mismatched_slots = Vec::new();
    for index in 0..2 {
        match classification.slot(index) {
            SlotOutcome::Absent => {}
            SlotOutcome::Invalid(CorruptReason::OwnerMismatch { path, .. }) => {
                mismatched_slots.push(path.clone());
            }
            SlotOutcome::Valid(_) | SlotOutcome::FutureProtocol(_) | SlotOutcome::Invalid(_) => {
                return Ok(());
            }
        }
    }
    if mismatched_slots.is_empty() {
        return Ok(());
    }

    lease.validate_exclusive(paths)?;
    for path in &mismatched_slots {
        lease.validate_exclusive(paths)?;
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(RebuildError::RemoveStateSlot {
                    path: path.clone(),
                    source,
                });
            }
        }
    }
    let removed = mismatched_slots
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    // Keep successful cache recovery available for opt-in diagnostics without
    // splitting the foreground CLI's progress renderer at the default INFO level.
    tracing::debug!(
        slots = %removed,
        reason = "project identity mismatch after move or copy",
        "replaced stale foreign index state slots"
    );
    Ok(())
}

/// Escalate an ALREADY-AUTHORIZED namespace to a destructive full rebuild using
/// the exclusive lease the authorization still retains.
///
/// This is the migration entry point for an incremental sync that classified
/// `Missing`, `Outdated`, `Replaced`, or a recoverable `Building` under its one
/// outer exclusive lease (frozen plan lines 557-565), and for one whose
/// writer of a `Current` namespace handed its lease back to rebuild it
/// ([`crate::Store::into_rebuild_authorization`], the only way an incremental
/// sync's authorization records `Current`). No lease is acquired
/// here: doing so would be a nested acquisition of a lock this process already
/// holds. The retained authorization's status is the accepted classification,
/// so no reclassification-after-precheck TOCTOU is possible.
pub fn resume_full_rebuild(
    paths: &IndexPaths,
    authorization: crate::connection::StoreWriteAuthorization,
) -> Result<FullRebuild, RebuildError> {
    resume_full_rebuild_with(paths, authorization, &mut NoFault)
}

fn resume_full_rebuild_with(
    paths: &IndexPaths,
    authorization: crate::connection::StoreWriteAuthorization,
    fault: &mut impl RebuildFault,
) -> Result<FullRebuild, RebuildError> {
    if authorization.purpose() != StoreWritePurpose::IncrementalSync {
        return Err(RebuildError::Store(StoreError::WritePurposeRejected {
            purpose: authorization.purpose(),
            status: authorization.status().clone(),
        }));
    }
    // Only the states the sync gate escalates may migrate, and a `Current`
    // namespace whose sync writer handed its lease back. `Uninitialized` is
    // never escalated: it is reserved for an explicit `init`.
    match authorization.status() {
        crate::ExtractionStatus::Missing
        | crate::ExtractionStatus::Outdated { .. }
        | crate::ExtractionStatus::Replaced { .. }
        | crate::ExtractionStatus::Current
        | crate::ExtractionStatus::Building { .. } => {}
        other => {
            return Err(RebuildError::Store(StoreError::WritePurposeRejected {
                purpose: authorization.purpose(),
                status: other.clone(),
            }));
        }
    }
    let lease = authorization.clone_lease();
    refuse_tombstoned_namespace(paths, &lease)?;
    refuse_newer_schema_database(paths, &lease)?;
    begin_from_authorization(paths, lease, RebuildKind::Reindex, authorization, fault)
}

/// Shared destructive prologue: publish `phase=building` BEFORE deleting any
/// database byte, then remove only the database files — all under the one
/// already-held exclusive lease carried by `authorization`. Any explicit-init
/// OwnerMismatch slot normalization is already complete before this authorized
/// prologue and did not touch a database byte.
fn begin_from_authorization(
    paths: &IndexPaths,
    lease: IndexLease,
    kind: RebuildKind,
    authorization: crate::connection::StoreWriteAuthorization,
    fault: &mut impl RebuildFault,
) -> Result<FullRebuild, RebuildError> {
    let replaced_artifact = if authorization.status() == &crate::ExtractionStatus::Missing {
        lease.validate_exclusive(paths)?;
        first_existing_database_artifact(paths)?
    } else {
        None
    };
    // `phase=building` is durable BEFORE any destructive database work, so an
    // interruption leaves an explicit, owner-bound marker instead of a bare DB.
    publish_index_state(paths, &lease, StatePhase::Building)?;
    checkpoint(fault, RebuildCheckpoint::BuildingPublished)?;
    checkpoint(fault, RebuildCheckpoint::BeforeDatabaseRemoval)?;
    remove_database_files(paths, &lease)?;
    checkpoint(fault, RebuildCheckpoint::DatabaseRemoved)?;
    if let Some(path) = replaced_artifact {
        // This is successful internal recovery, not a user-facing warning.
        // DEBUG preserves observability without interleaving raw logs with init.
        tracing::debug!(
            path = %path.display(),
            reason = "missing state slots",
            "replaced stale foreign index database"
        );
    }

    Ok(FullRebuild {
        paths: paths.clone(),
        lease,
        kind,
        _authorization: authorization,
    })
}

impl FullRebuild {
    /// Which lifecycle command owns this rebuild.
    #[must_use]
    pub fn kind(&self) -> RebuildKind {
        self.kind
    }

    /// The resolved paths this rebuild is bound to.
    #[must_use]
    pub fn paths(&self) -> &IndexPaths {
        &self.paths
    }

    /// Consume the unopened capability and open its one final SQLite writer.
    /// Consuming `self` makes a second live writer structurally impossible.
    pub fn open_store(self) -> Result<ActiveFullRebuild, RebuildError> {
        self.open_store_with(|| {})
    }

    fn open_store_with(
        self,
        before_open: impl FnOnce(),
    ) -> Result<ActiveFullRebuild, RebuildError> {
        let store = Store::open_rebuild_target_with(&self.paths, &self.lease, before_open)?;
        Ok(ActiveFullRebuild {
            paths: self.paths,
            lease: self.lease,
            kind: self.kind,
            _authorization: self._authorization,
            store: Some(store),
        })
    }
}

impl ActiveFullRebuild {
    /// The resolved paths this active rebuild is bound to.
    #[must_use]
    pub fn paths(&self) -> &IndexPaths {
        &self.paths
    }

    /// Access the exact writer owned by this rebuild.
    #[must_use]
    pub fn store(&self) -> &Store {
        self.store
            .as_ref()
            .expect("an active rebuild owns its writer until finish")
    }

    /// Mutably access the exact writer owned by this rebuild.
    #[must_use]
    pub fn store_mut(&mut self) -> &mut Store {
        self.store
            .as_mut()
            .expect("an active rebuild owns its writer until finish")
    }

    /// Apply the full-index pragma profile only after revalidating the retained
    /// fixed-lock capability at this pragma mutation boundary.
    pub fn set_bulk_index_pragmas(&self) -> Result<(), RebuildError> {
        let store = self
            .store
            .as_ref()
            .expect("an active rebuild owns its writer until finish");
        let path = store.path().to_path_buf();
        let pragma = |result: rusqlite::Result<()>| {
            result.map_err(|source| RebuildError::Finalize {
                step: "set bulk-index pragmas",
                path: path.clone(),
                source,
            })
        };
        store.validate_state_write_authority()?;
        pragma(store.connection().pragma_update(None, "synchronous", "OFF"))?;
        store.validate_state_write_authority()?;
        pragma(
            store
                .connection()
                .pragma_update(None, "cache_size", -262_144),
        )?;
        store.validate_state_write_authority()?;
        pragma(store.connection().pragma_update(None, "mmap_size", 0_i64))?;
        if !matches!(std::env::var(crate::CODEGRAPH_NO_WAL_DEFER), Ok(value) if value == "1") {
            store.validate_state_write_authority()?;
            pragma(
                store
                    .connection()
                    .pragma_update(None, "wal_autocheckpoint", 0),
            )?;
        }
        Ok(())
    }

    /// Apply the bulk-index WAL valve only after revalidating the retained
    /// capability at the checkpoint mutation boundary.
    pub fn checkpoint_wal_if_over(&self, threshold_bytes: u64) -> Result<bool, RebuildError> {
        let store = self
            .store
            .as_ref()
            .expect("an active rebuild owns its writer until finish");
        if store.wal_size_bytes()? <= threshold_bytes {
            return Ok(false);
        }
        store.validate_state_write_authority()?;
        store
            .connection()
            .pragma_update(None, "wal_checkpoint", "TRUNCATE")
            .map_err(|source| RebuildError::Finalize {
                step: "checkpoint bulk-index WAL valve",
                path: store.path().to_path_buf(),
                source,
            })?;
        Ok(true)
    }

    /// Explicit fallible completion. Every step runs under the same retained
    /// exclusive lease; any failure propagates and leaves the namespace
    /// `Building` and unreadable.
    pub fn finish(self) -> Result<(), RebuildError> {
        self.finish_with(&mut NoFault)
    }

    fn finish_with(mut self, fault: &mut impl RebuildFault) -> Result<(), RebuildError> {
        // `finish` consumes the handle, so a caller cannot finalize twice and an
        // abandoned rebuild can only reach the publication-free Drop path.
        let store = self
            .store
            .as_ref()
            .expect("an active rebuild owns its final writer until finish");
        let db_path = store.path().to_path_buf();
        // Drawn before any finalization write, so a failing generator leaves
        // the namespace `Building` like every other finalization fault.
        let binding = crate::database_binding::generate()
            .map_err(|source| StoreError::GenerateNamespaceBinding { source })?;

        checkpoint(fault, RebuildCheckpoint::BeforePragmasRestored)?;
        restore_default_pragmas(store, &db_path)?;
        checkpoint(fault, RebuildCheckpoint::PragmasRestored)?;

        checkpoint(fault, RebuildCheckpoint::BeforeCompaction)?;
        compact(store, &db_path)?;
        checkpoint(fault, RebuildCheckpoint::Compacted)?;

        checkpoint(fault, RebuildCheckpoint::BeforeVersionStamp)?;
        store.stamp_extraction_version()?;
        store.stamp_namespace_binding(&binding)?;
        checkpoint(fault, RebuildCheckpoint::VersionStamped)?;

        // The stamp and the binding must live in the main database file, not
        // only in the WAL: a Current namespace is corroborated from main-file
        // bytes.
        checkpoint(fault, RebuildCheckpoint::BeforeStampCheckpoint)?;
        store.checkpoint_wal_truncate()?;
        checkpoint(fault, RebuildCheckpoint::StampCheckpointed)?;

        // Close the final SQLite connection (and drop its lease clone) BEFORE
        // publishing Current, so no writer handle survives the transition. The
        // outer lease below is still held by `self`.
        checkpoint(fault, RebuildCheckpoint::BeforeConnectionClose)?;
        let store = self
            .store
            .take()
            .expect("the validated final writer is still owned before close");
        store.close()?;
        checkpoint(fault, RebuildCheckpoint::ConnectionClosed)?;

        checkpoint(fault, RebuildCheckpoint::BeforeCurrentPublication)?;
        publish_rebuilt_current(&self.paths, &self.lease, &binding)?;
        checkpoint(fault, RebuildCheckpoint::CurrentPublished)?;

        if self.kind == RebuildKind::ExplicitInit {
            // Current+tombstone is deliberately fail-closed. Revalidate the same
            // retained fixed-lock handle immediately before the removal
            // operation, then inject any deterministic failure AT that operation.
            checkpoint(fault, RebuildCheckpoint::BeforeTombstoneRemoval)?;
            self.lease.validate_exclusive(&self.paths)?;
            remove_tombstone(&self.paths, fault)?;
        }
        checkpoint(fault, RebuildCheckpoint::AfterTombstoneRemoval)?;
        Ok(())
    }

    /// Run the publication-free emergency cleanup used by [`Drop`]. The callback
    /// is a private deterministic test seam at the last pre-close boundary;
    /// production passes a no-op. Returning the close result lets the regression
    /// prove that this path uses [`Store::close`]'s state gate rather than a raw
    /// field drop. Validation and SQLite close remain separate API calls, so this
    /// is an explicit best-effort boundary, not a claim of portable atomicity.
    fn emergency_cleanup_with(
        &mut self,
        before_close: impl FnOnce(),
    ) -> Option<Result<(), StoreError>> {
        let store = self.store.take()?;
        let path = store.path().to_path_buf();
        if let Err(error) = restore_default_pragmas(&store, &path) {
            log_emergency_cleanup_error("restore default pragmas", &path, &error);
        }
        if let Err(error) = compact(&store, &path) {
            log_emergency_cleanup_error("compact the database", &path, &error);
        }
        before_close();
        Some(store.close())
    }
}

impl Drop for ActiveFullRebuild {
    fn drop(&mut self) {
        // Emergency cleanup is deliberately limited to operations safe while
        // `phase=building`: best-effort pragma restoration/checkpoint and compact,
        // each guarded by a fresh validation of the retained capability, followed
        // by the explicit state-gated final connection close. There is no
        // state-publication or tombstone-removal call in this path, so Drop
        // structurally cannot publish Current.
        if let Some(Err(error)) = self.emergency_cleanup_with(|| {}) {
            let path = self.paths.current_db();
            log_emergency_cleanup_error("close the final SQLite connection", &path, &error);
        }
    }
}

fn log_emergency_cleanup_error(step: &str, path: &std::path::Path, error: &dyn std::fmt::Display) {
    // This crate intentionally has no logger dependency. STDERR is protocol-safe
    // for CLI and stdio-MCP callers, unlike stdout. Ignore the write result so an
    // emergency cleanup diagnostic can never turn Drop into a panic.
    let _ = writeln!(
        io::stderr().lock(),
        "codegraph-store: emergency rebuild cleanup could not {step} for {}: {error}",
        path.display()
    );
}

impl std::ops::Deref for ActiveFullRebuild {
    type Target = Store;

    fn deref(&self) -> &Self::Target {
        self.store()
    }
}

impl std::ops::DerefMut for ActiveFullRebuild {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.store_mut()
    }
}

fn restore_default_pragmas(store: &Store, path: &std::path::Path) -> Result<(), RebuildError> {
    store.validate_state_write_authority()?;
    store
        .connection()
        .pragma_update(None, "wal_checkpoint", "TRUNCATE")
        .map_err(|source| RebuildError::Finalize {
            step: RebuildCheckpoint::PragmasRestored.label(),
            path: path.to_path_buf(),
            source,
        })?;
    store.validate_state_write_authority()?;
    store
        .connection()
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(|source| RebuildError::Finalize {
            step: RebuildCheckpoint::PragmasRestored.label(),
            path: path.to_path_buf(),
            source,
        })?;
    Ok(())
}

fn compact(store: &Store, path: &std::path::Path) -> Result<(), RebuildError> {
    store.validate_state_write_authority()?;
    store
        .connection()
        .pragma_update(None, "wal_checkpoint", "TRUNCATE")
        .map_err(|source| RebuildError::Finalize {
            step: RebuildCheckpoint::Compacted.label(),
            path: path.to_path_buf(),
            source,
        })?;
    store.validate_state_write_authority()?;
    let mut statement = store
        .connection()
        .prepare("PRAGMA incremental_vacuum")
        .map_err(|source| RebuildError::Finalize {
            step: RebuildCheckpoint::Compacted.label(),
            path: path.to_path_buf(),
            source,
        })?;
    let mut rows = statement
        .query([])
        .map_err(|source| RebuildError::Finalize {
            step: RebuildCheckpoint::Compacted.label(),
            path: path.to_path_buf(),
            source,
        })?;
    while rows
        .next()
        .map_err(|source| RebuildError::Finalize {
            step: RebuildCheckpoint::Compacted.label(),
            path: path.to_path_buf(),
            source,
        })?
        .is_some()
    {}
    Ok(())
}

fn checkpoint(
    fault: &mut impl RebuildFault,
    checkpoint: RebuildCheckpoint,
) -> Result<(), RebuildError> {
    fault
        .at(checkpoint)
        .map_err(|source| RebuildError::Interrupted {
            step: checkpoint.label(),
            source,
        })
}

/// Acquire the one outer exclusive lease for a rebuild. A lockless existing
/// root is eligible for permanent-lock creation only after a Missing precheck;
/// because creating the file does not yet possess its kernel lock, the recovery
/// arm re-asserts Missing while holding the returned lease before authorizing
/// any state publication or database mutation.
///
/// An automatic initialization refuses residue before it creates the lock, and
/// at the re-assertion also accepts `Current`: a builder that took the new
/// lock first has finished the namespace, and the gate under this lease
/// corroborates it and reports it already current.
///
/// Creating that lock, as creating a new namespace does, first compares the
/// project folder it opens with the one `paths` were resolved for and refuses
/// another one with [`IndexLeaseError::ProjectReplaced`]
/// ([`IndexLease::create_exclusive_in_existing_root`]).
fn acquire_outer_exclusive(
    paths: &IndexPaths,
    kind: RebuildKind,
    deadline: Instant,
    cancelled: impl FnMut() -> bool,
) -> Result<IndexLease, RebuildError> {
    let mut cancelled = cancelled;
    match IndexLease::acquire_or_create_exclusive(paths, deadline, &mut cancelled) {
        Ok(lease) => Ok(lease),
        Err(IndexLeaseError::LockNotFound { .. })
            if Store::extraction_status(paths) == crate::ExtractionStatus::Missing =>
        {
            // A newer codegraph's database stops the rebuild before the lock
            // exists; the check is repeated under the lease (OD-19).
            newer_schema_check(paths)?;
            if kind == RebuildKind::AutoInit {
                refuse_auto_init_residue(paths)?;
            }
            let lease = IndexLease::create_exclusive_in_existing_root(paths, deadline, cancelled)?;
            let status = Store::extraction_status(paths);
            let accepted = status == crate::ExtractionStatus::Missing
                || (kind == RebuildKind::AutoInit && status == crate::ExtractionStatus::Current);
            if !accepted {
                return Err(RebuildError::LocklessTakeoverStateChanged {
                    path: paths
                        .permanent_lock()
                        .parent()
                        .expect("the permanent lock always belongs to the current index root")
                        .to_path_buf(),
                    status,
                });
            }
            Ok(lease)
        }
        Err(error) => Err(error.into()),
    }
}

fn remove_database_files(paths: &IndexPaths, lease: &IndexLease) -> Result<(), RebuildError> {
    let db = paths.current_db();
    for path in [
        db.clone(),
        database_sidecar_path(&db, "-wal"),
        database_sidecar_path(&db, "-shm"),
    ] {
        lease.validate_exclusive(paths)?;
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(RebuildError::RemoveDatabase { path, source }),
        }
    }
    Ok(())
}

fn remove_tombstone(paths: &IndexPaths, fault: &mut impl RebuildFault) -> Result<(), RebuildError> {
    let path = paths.tombstone();
    match fault.remove_tombstone(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(RebuildError::RemoveTombstone { path, source }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CURRENT_EXTRACTION_VERSION, EXTRACTION_VERSION_KEY, ExtractionStatus};
    use std::time::Duration;

    struct TempProject(PathBuf);

    impl TempProject {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "codegraph-rebuild-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&path).expect("create rebuild unit project");
            Self(path.canonicalize().expect("canonicalize rebuild project"))
        }

        fn paths(&self) -> IndexPaths {
            IndexPaths::resolve(&self.0, None).expect("resolve rebuild unit paths")
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn deadline() -> Instant {
        Instant::now()
            .checked_add(Duration::from_secs(10))
            .expect("rebuild unit deadline")
    }

    /// Bounded deadline for refusal probes. It is NOT timing evidence: every
    /// assertion using it also pins the classified state, and a lease-contention
    /// refusal is rejected outright in [`assert_unreadable`].
    fn short_deadline() -> Instant {
        Instant::now()
            .checked_add(Duration::from_millis(50))
            .expect("rebuild unit short deadline")
    }

    struct FailAt(RebuildCheckpoint);

    impl RebuildFault for FailAt {
        fn at(&mut self, checkpoint: RebuildCheckpoint) -> io::Result<()> {
            if checkpoint == self.0 {
                Err(io::Error::other(format!(
                    "injected rebuild fault at {checkpoint:?}"
                )))
            } else {
                Ok(())
            }
        }
    }

    struct FailTombstoneRemoval;

    impl RebuildFault for FailTombstoneRemoval {
        fn at(&mut self, _checkpoint: RebuildCheckpoint) -> io::Result<()> {
            Ok(())
        }

        fn remove_tombstone(&mut self, _path: &std::path::Path) -> io::Result<()> {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected failure at tombstone removal operation",
            ))
        }
    }

    struct PublishUninitializedBeforeAuthorization {
        paths: IndexPaths,
    }

    impl RebuildFault for PublishUninitializedBeforeAuthorization {
        fn at(&mut self, checkpoint: RebuildCheckpoint) -> io::Result<()> {
            if checkpoint != RebuildCheckpoint::BeforeWriteAuthorization {
                return Ok(());
            }
            let record = serde_json::json!({
                "sequence": 0,
                "storageProtocol": crate::CURRENT_STORAGE_PROTOCOL,
                "extractionVersion": CURRENT_EXTRACTION_VERSION,
                "phase": "uninitialized",
                "projectIdentity": self.paths.project_identity(),
                "checksum": crate::checksum_hex(
                    0,
                    crate::CURRENT_STORAGE_PROTOCOL,
                    CURRENT_EXTRACTION_VERSION,
                    "uninitialized",
                    self.paths.project_identity(),
                ),
            });
            std::fs::write(
                &self.paths.state_slots()[0],
                serde_json::to_vec(&record).expect("serialize test state"),
            )
        }
    }

    /// Replaces the fixed permanent lock immediately before the `phase=current`
    /// publication, so the publication itself fails AFTER the database was fully
    /// finalized and closed.
    struct ReplaceLockBeforeCurrent {
        lock: PathBuf,
        displaced: PathBuf,
    }

    struct ReplaceLockAt {
        checkpoint: RebuildCheckpoint,
        lock: PathBuf,
        displaced: PathBuf,
    }

    impl RebuildFault for ReplaceLockAt {
        fn at(&mut self, checkpoint: RebuildCheckpoint) -> io::Result<()> {
            if checkpoint == self.checkpoint {
                std::fs::rename(&self.lock, &self.displaced)?;
                std::fs::write(&self.lock, b"replacement at mutation boundary")?;
            }
            Ok(())
        }
    }

    impl RebuildFault for ReplaceLockBeforeCurrent {
        fn at(&mut self, checkpoint: RebuildCheckpoint) -> io::Result<()> {
            if checkpoint == RebuildCheckpoint::BeforeCurrentPublication {
                std::fs::rename(&self.lock, &self.displaced)?;
                std::fs::write(&self.lock, b"late replacement")?;
            }
            Ok(())
        }
    }

    fn build_graph(store: &Store) {
        store
            .set_project_metadata("indexed_with_version", "test")
            .expect("write a metadata row into the rebuild target");
    }

    fn sidecars(paths: &IndexPaths) -> Vec<PathBuf> {
        let db = paths.current_db();
        ["-wal", "-shm"]
            .into_iter()
            .map(|suffix| {
                let mut native = db.as_os_str().to_os_string();
                native.push(suffix);
                PathBuf::from(native)
            })
            .filter(|path| path.exists())
            .collect()
    }

    /// Fail-closed with NO writer holding the lease: the read gate must refuse on
    /// state/artifact grounds, not merely because acquisition timed out.
    fn assert_unreadable(paths: &IndexPaths, context: &str) {
        let error = Store::open_for_read(paths, short_deadline(), || false)
            .err()
            .unwrap_or_else(|| panic!("{context}: an unfinished rebuild must not be readable"));
        assert!(
            !matches!(error, StoreError::Lease(_)),
            "{context}: refusal must be a state/artifact refusal, not lease contention: {error}"
        );
        assert_ne!(
            Store::extraction_status(paths),
            ExtractionStatus::Current,
            "{context}: an unfinished rebuild must never classify Current"
        );
    }

    /// Fail-closed while the rebuild still holds its exclusive lease: any refusal
    /// (state or bounded shared-acquisition timeout) is acceptable, but the state
    /// must not be Current.
    fn assert_unreadable_under_writer(paths: &IndexPaths, context: &str) {
        assert!(
            Store::open_for_read(paths, short_deadline(), || false).is_err(),
            "{context}: a building namespace must never be readable"
        );
        assert_ne!(
            Store::extraction_status(paths),
            ExtractionStatus::Current,
            "{context}: a building namespace must never classify Current"
        );
    }

    /// Publish the authoritative `uninitialized` slot and then the tombstone, in
    /// the exact order `uninit --force` uses, so the staged residue is a genuine
    /// interrupted-uninit namespace rather than a contradictory Current+tombstone.
    fn stage_interrupted_uninit(paths: &IndexPaths) {
        let lease = IndexLease::acquire_exclusive_existing(paths, deadline(), || false)
            .expect("acquire exclusive to stage an interrupted uninit");
        publish_index_state(paths, &lease, StatePhase::Uninitialized)
            .expect("publish the uninitialized slot");
        std::fs::write(paths.tombstone(), b"uninitialized").expect("publish the tombstone");
        drop(lease);
        assert_eq!(
            Store::extraction_status(paths),
            ExtractionStatus::Uninitialized
        );
    }

    fn run_successful_rebuild(paths: &IndexPaths, kind: RebuildKind) {
        let rebuild = begin_full_rebuild(paths, kind, deadline(), || false)
            .expect("begin a destructive rebuild");
        let rebuild = rebuild.open_store().expect("open the rebuild target");
        build_graph(&rebuild);
        rebuild.finish().expect("finish the rebuild");
    }

    #[test]
    fn successful_rebuild_publishes_readable_current_after_every_finalization_step() {
        let project = TempProject::new("happy");
        let paths = project.paths();

        let rebuild = begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
            .expect("begin the initial rebuild");
        // `phase=building` is durable before the graph exists, and the namespace
        // is not readable while it builds.
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building {
                built: CURRENT_EXTRACTION_VERSION
            }
        );
        assert_unreadable_under_writer(&paths, "mid-rebuild");

        let rebuild = rebuild.open_store().expect("open the rebuild target");
        build_graph(&rebuild);
        rebuild.finish().expect("finish the rebuild");

        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        assert!(
            sidecars(&paths).is_empty(),
            "the final checkpoint/compaction/close pipeline must satisfy the sidecar-free Current contract: {:?}",
            sidecars(&paths)
        );
        let store = Store::open_for_read(&paths, deadline(), || false)
            .expect("a finalized namespace must be readable through the state gate");
        assert_eq!(
            store
                .get_project_metadata(EXTRACTION_VERSION_KEY)
                .expect("read the extraction stamp"),
            Some(CURRENT_EXTRACTION_VERSION.to_string()),
            "the stamp must be checkpointed into the main database file"
        );
    }

    #[test]
    fn every_rebuild_fault_leaves_building_or_missing_and_unreadable() {
        let pre_current = [
            RebuildCheckpoint::BeforeWriteAuthorization,
            RebuildCheckpoint::BuildingPublished,
            RebuildCheckpoint::BeforeDatabaseRemoval,
            RebuildCheckpoint::DatabaseRemoved,
            RebuildCheckpoint::BeforePragmasRestored,
            RebuildCheckpoint::PragmasRestored,
            RebuildCheckpoint::BeforeCompaction,
            RebuildCheckpoint::Compacted,
            RebuildCheckpoint::BeforeVersionStamp,
            RebuildCheckpoint::VersionStamped,
            RebuildCheckpoint::BeforeStampCheckpoint,
            RebuildCheckpoint::StampCheckpointed,
            RebuildCheckpoint::BeforeConnectionClose,
            RebuildCheckpoint::ConnectionClosed,
            RebuildCheckpoint::BeforeCurrentPublication,
        ];

        for checkpoint in pre_current {
            let project = TempProject::new("fault");
            let paths = project.paths();
            let mut fault = FailAt(checkpoint);

            let begun = begin_full_rebuild_with(
                &paths,
                RebuildKind::ExplicitInit,
                deadline(),
                || false,
                &mut fault,
            );
            match begun {
                Err(error) => {
                    assert!(
                        matches!(error, RebuildError::Interrupted { .. }),
                        "fault={checkpoint:?} must interrupt begin: {error}"
                    );
                }
                Ok(rebuild) => {
                    let rebuild = rebuild.open_store().expect("open the rebuild target");
                    build_graph(&rebuild);
                    let error = rebuild
                        .finish_with(&mut fault)
                        .expect_err("the injected fault must interrupt finalization");
                    assert!(
                        matches!(error, RebuildError::Interrupted { .. }),
                        "fault={checkpoint:?} must interrupt finish: {error}"
                    );
                }
            }

            let status = Store::extraction_status(&paths);
            assert!(
                matches!(
                    status,
                    ExtractionStatus::Building { .. } | ExtractionStatus::Missing
                ),
                "fault={checkpoint:?} must leave Building or Missing, got {status:?}"
            );
            assert_unreadable(&paths, &format!("fault={checkpoint:?}"));
        }
    }

    #[test]
    fn faults_at_or_after_current_publication_have_already_published_current() {
        for checkpoint in [
            RebuildCheckpoint::CurrentPublished,
            RebuildCheckpoint::AfterTombstoneRemoval,
        ] {
            let project = TempProject::new("post-current");
            let paths = project.paths();
            let mut fault = FailAt(checkpoint);

            let rebuild = begin_full_rebuild_with(
                &paths,
                RebuildKind::ExplicitInit,
                deadline(),
                || false,
                &mut fault,
            )
            .expect("begin the rebuild");
            let rebuild = rebuild.open_store().expect("open the rebuild target");
            build_graph(&rebuild);
            let error = rebuild
                .finish_with(&mut fault)
                .expect_err("the injected fault must be reported");
            assert!(matches!(error, RebuildError::Interrupted { .. }), "{error}");

            // Current is published LAST, so a fault at/after it observes Current:
            // the ordering guarantee is that nothing before it can be readable.
            assert_eq!(
                Store::extraction_status(&paths),
                ExtractionStatus::Current,
                "fault={checkpoint:?}"
            );
        }
    }

    #[test]
    fn explicit_init_recovery_publication_faults_leave_only_protocol_valid_states() {
        for (checkpoint, expected_step, expected_status) in [
            (
                RebuildCheckpoint::BuildingPublished,
                "publish phase=building",
                ExtractionStatus::Building {
                    built: CURRENT_EXTRACTION_VERSION,
                },
            ),
            (
                RebuildCheckpoint::CurrentPublished,
                "publish phase=current",
                ExtractionStatus::Current,
            ),
        ] {
            let project = TempProject::new("explicit-init-recovery-fault");
            let paths = project.paths();
            run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
            stage_interrupted_uninit(&paths);
            let mut fault = FailAt(checkpoint);

            let begun = begin_full_rebuild_with(
                &paths,
                RebuildKind::ExplicitInit,
                deadline(),
                || false,
                &mut fault,
            );
            let error = match begun {
                Err(error) => error,
                Ok(rebuild) => {
                    let rebuild = rebuild
                        .open_store()
                        .expect("open explicit-init recovery writer");
                    build_graph(&rebuild);
                    rebuild
                        .finish_with(&mut fault)
                        .expect_err("publication checkpoint must interrupt recovery")
                }
            };
            match error {
                RebuildError::Interrupted { step, source } => {
                    assert_eq!(step, expected_step, "checkpoint={checkpoint:?}");
                    assert_eq!(source.kind(), io::ErrorKind::Other);
                }
                other => panic!("checkpoint={checkpoint:?}: unexpected error {other:?}"),
            }

            assert_eq!(
                Store::extraction_status(&paths),
                expected_status,
                "checkpoint={checkpoint:?} must publish a complete protocol state"
            );
            assert!(
                paths.tombstone().is_file(),
                "checkpoint={checkpoint:?}: recovery interruption retains tombstone"
            );
            assert!(
                paths.state_slots().iter().all(|slot| slot.is_file()),
                "checkpoint={checkpoint:?}: both crash-safe slots remain present"
            );

            run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
            assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
            assert!(
                !paths.tombstone().exists(),
                "a later successful explicit init removes the retained tombstone"
            );
        }
    }

    #[test]
    fn failed_current_publication_after_finalization_never_becomes_readable_current() {
        let project = TempProject::new("publish-fails");
        let paths = project.paths();
        let displaced = paths.current_root().join("displaced-index.lock");
        let mut fault = ReplaceLockBeforeCurrent {
            lock: paths.permanent_lock(),
            displaced,
        };

        let rebuild = begin_full_rebuild_with(
            &paths,
            RebuildKind::ExplicitInit,
            deadline(),
            || false,
            &mut fault,
        )
        .expect("begin the rebuild");
        let rebuild = rebuild.open_store().expect("open the rebuild target");
        build_graph(&rebuild);
        let error = rebuild
            .finish_with(&mut fault)
            .expect_err("a replaced permanent lock must fail the Current publication");
        assert!(
            matches!(
                error,
                RebuildError::Publish(StatePublishError::Lease(
                    IndexLeaseValidationError::PermanentLockChanged { .. }
                ))
            ),
            "unexpected error: {error}"
        );

        // The database WAS finalized and closed before the publication attempt,
        // yet the namespace must not be reported as a readable Current.
        assert!(
            sidecars(&paths).is_empty(),
            "the final connection must already be closed: {:?}",
            sidecars(&paths)
        );
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building {
                built: CURRENT_EXTRACTION_VERSION
            },
            "a failed Current publication must leave phase=building"
        );
        assert_unreadable(&paths, "failed Current publication");
    }

    #[test]
    fn stale_lease_is_rejected_at_every_destructive_and_finalization_mutation_boundary() {
        for checkpoint in [
            RebuildCheckpoint::BeforeDatabaseRemoval,
            RebuildCheckpoint::BeforePragmasRestored,
            RebuildCheckpoint::BeforeCompaction,
            RebuildCheckpoint::BeforeVersionStamp,
            RebuildCheckpoint::BeforeStampCheckpoint,
            RebuildCheckpoint::BeforeConnectionClose,
            RebuildCheckpoint::BeforeCurrentPublication,
            RebuildCheckpoint::BeforeTombstoneRemoval,
        ] {
            let project = TempProject::new("stale-boundary");
            let paths = project.paths();
            let displaced = paths.current_root().join(format!(
                "displaced-{}.lock",
                checkpoint.label().replace(' ', "-")
            ));
            let mut fault = ReplaceLockAt {
                checkpoint,
                lock: paths.permanent_lock(),
                displaced,
            };

            let begun = begin_full_rebuild_with(
                &paths,
                RebuildKind::ExplicitInit,
                deadline(),
                || false,
                &mut fault,
            );
            let error = match begun {
                Err(error) => error,
                Ok(rebuild) => {
                    let rebuild = rebuild.open_store().expect("open the final writer");
                    build_graph(&rebuild);
                    if checkpoint == RebuildCheckpoint::BeforeTombstoneRemoval {
                        std::fs::write(paths.tombstone(), b"retained")
                            .expect("stage tombstone for the removal boundary");
                    }
                    rebuild
                        .finish_with(&mut fault)
                        .expect_err("a replaced lock must reject the next mutation")
                }
            };
            assert!(
                matches!(
                    error,
                    RebuildError::LeaseValidation(
                        IndexLeaseValidationError::PermanentLockChanged { .. }
                    ) | RebuildError::Store(StoreError::LeaseValidation(
                        IndexLeaseValidationError::PermanentLockChanged { .. }
                    )) | RebuildError::Publish(StatePublishError::Lease(
                        IndexLeaseValidationError::PermanentLockChanged { .. }
                    ))
                ),
                "checkpoint={checkpoint:?}: unexpected stale-lease result: {error}"
            );
            if checkpoint == RebuildCheckpoint::BeforeTombstoneRemoval {
                assert!(
                    paths.tombstone().exists(),
                    "stale authority must be rejected before tombstone removal"
                );
            } else {
                assert_ne!(
                    Store::extraction_status(&paths),
                    ExtractionStatus::Current,
                    "checkpoint={checkpoint:?}: stale authority must not publish Current"
                );
            }
        }
    }

    #[test]
    fn stale_lease_is_rejected_immediately_before_write_capable_sqlite_open() {
        let project = TempProject::new("stale-write-open");
        let paths = project.paths();
        let rebuild = begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
            .expect("begin rebuild before stale-open injection");
        let displaced = paths.current_root().join("displaced-before-open.lock");
        let error = rebuild
            .open_store_with(|| {
                std::fs::rename(paths.permanent_lock(), &displaced)
                    .expect("displace fixed lock before SQLite open");
                std::fs::write(paths.permanent_lock(), b"replacement before SQLite open")
                    .expect("install replacement lock");
            })
            .expect_err("stale capability must reject the write-capable open");
        assert!(
            matches!(
                error,
                RebuildError::Store(StoreError::LeaseValidation(
                    IndexLeaseValidationError::PermanentLockChanged { .. }
                ))
            ),
            "unexpected stale-open error: {error}"
        );
        assert!(
            !paths.current_db().exists(),
            "revalidation must happen immediately before SQLite creates the DB"
        );
    }

    #[test]
    fn rebuild_bulk_pragmas_turn_memory_mapping_off() {
        let project = TempProject::new("bulk-mmap");
        let paths = project.paths();
        let rebuild = begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
            .expect("begin the rebuild")
            .open_store()
            .expect("open the rebuild target");
        let mmap_size = |rebuild: &ActiveFullRebuild| -> i64 {
            rebuild
                .store()
                .connection()
                .query_row("PRAGMA mmap_size", [], |row| row.get(0))
                .expect("read mmap_size")
        };
        assert_eq!(
            mmap_size(&rebuild),
            268_435_456,
            "the target opens like any writer"
        );
        rebuild
            .set_bulk_index_pragmas()
            .expect("enable bulk pragmas");
        assert_eq!(
            mmap_size(&rebuild),
            0,
            "a full index reads its pages through the page cache, not a second mapping"
        );
    }

    #[test]
    fn dropping_an_unfinished_rebuild_never_publishes_current() {
        let project = TempProject::new("drop");
        let paths = project.paths();

        {
            let rebuild =
                begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
                    .expect("begin the rebuild");
            let rebuild = rebuild.open_store().expect("open the rebuild target");
            rebuild
                .set_bulk_index_pragmas()
                .expect("enable bulk pragmas before emergency cleanup");
            build_graph(&rebuild);
            drop(rebuild);
        }

        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building {
                built: CURRENT_EXTRACTION_VERSION
            },
            "Drop is emergency cleanup only and must never publish Current"
        );
        assert!(
            sidecars(&paths).is_empty(),
            "Drop must best-effort checkpoint and close its writer: {:?}",
            sidecars(&paths)
        );
        assert_unreadable(&paths, "dropped rebuild");
    }

    #[test]
    fn emergency_cleanup_close_is_explicitly_state_gated() {
        let project = TempProject::new("drop-close-gate");
        let paths = project.paths();
        let mut rebuild =
            begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
                .expect("begin the rebuild")
                .open_store()
                .expect("open the rebuild target");
        rebuild
            .set_bulk_index_pragmas()
            .expect("enable bulk pragmas before emergency cleanup");
        build_graph(&rebuild);

        let displaced = paths
            .current_root()
            .join("displaced-before-drop-close.lock");
        let result = rebuild
            .emergency_cleanup_with(|| {
                // Deterministically replace the fixed lock AFTER emergency pragma
                // restoration/compaction and immediately BEFORE the shared
                // Store::close path validates. No sleep or race inference is used.
                std::fs::rename(paths.permanent_lock(), &displaced)
                    .expect("displace fixed lock before emergency close");
                std::fs::write(
                    paths.permanent_lock(),
                    b"replacement before emergency close",
                )
                .expect("install replacement lock before emergency close");
            })
            .expect("the active rebuild owns one writer to close");
        let error = result.expect_err("the explicit close gate must reject stale authority");
        assert!(
            matches!(
                error,
                StoreError::LeaseValidation(IndexLeaseValidationError::PermanentLockChanged { .. })
            ),
            "unexpected emergency-close result: {error}"
        );
        // The consumed Store necessarily falls back to Rust Drop after this
        // validation error. This assertion proves the explicit close boundary
        // was capability-gated; it does NOT claim validation+close atomicity or
        // that resource release can be suppressed after ownership is consumed.
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building {
                built: CURRENT_EXTRACTION_VERSION,
            },
            "emergency close rejection must not publish Current"
        );
        assert!(
            !paths.tombstone().exists(),
            "emergency cleanup must have no tombstone-removal or creation path"
        );
    }

    #[test]
    fn reindex_refusal_uses_the_status_accepted_by_under_lease_authorization() {
        let project = TempProject::new("authorization-status");
        let paths = project.paths();
        let lease = IndexLease::create_exclusive(&paths, deadline(), || false)
            .expect("stage a valid empty namespace");
        drop(lease);
        let mut fault = PublishUninitializedBeforeAuthorization {
            paths: paths.clone(),
        };

        let error = begin_full_rebuild_with(
            &paths,
            RebuildKind::Reindex,
            deadline(),
            || false,
            &mut fault,
        )
        .expect_err("Reindex must refuse the status accepted by authorization");
        assert!(
            matches!(
                error,
                RebuildError::UninitializedRequiresExplicitInit { .. }
            ),
            "unexpected error: {error}"
        );
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Uninitialized
        );
        assert!(
            !paths.current_db().exists(),
            "refusal from accepted authorization must precede DB mutation"
        );
    }

    #[test]
    fn only_successful_explicit_init_removes_the_tombstone() {
        let project = TempProject::new("tombstone-reindex");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        stage_interrupted_uninit(&paths);

        // An ordinary reindex is not authorized for an interrupted-uninit
        // namespace at all, so it can never reach tombstone removal.
        let error = begin_full_rebuild(&paths, RebuildKind::Reindex, deadline(), || false)
            .expect_err("a reindex must refuse an interrupted-uninit namespace");
        assert!(
            matches!(
                error,
                RebuildError::UninitializedRequiresExplicitInit { .. }
            ),
            "unexpected error: {error}"
        );
        assert!(
            paths.tombstone().exists(),
            "a refused reindex must never remove the tombstone"
        );

        // Explicit init: the tombstone is removed, but only after full success.
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        assert!(
            !paths.tombstone().exists(),
            "a successful explicit init must remove the tombstone"
        );
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    }

    #[test]
    fn a_successful_reindex_preserves_an_unrelated_tombstone_free_namespace() {
        // Complementary to the interrupted-uninit case: an ordinary reindex over a
        // clean Current namespace never touches the tombstone path either.
        let project = TempProject::new("tombstone-clean");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        run_successful_rebuild(&paths, RebuildKind::Reindex);
        assert!(
            !paths.tombstone().exists(),
            "a reindex must not create a tombstone"
        );
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    }

    #[test]
    fn an_earlier_fault_never_removes_the_tombstone() {
        let project = TempProject::new("tombstone-fault");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        stage_interrupted_uninit(&paths);

        let mut fault = FailAt(RebuildCheckpoint::ConnectionClosed);
        let rebuild = begin_full_rebuild_with(
            &paths,
            RebuildKind::ExplicitInit,
            deadline(),
            || false,
            &mut fault,
        )
        .expect("begin the rebuild");
        let rebuild = rebuild.open_store().expect("open the rebuild target");
        build_graph(&rebuild);
        rebuild
            .finish_with(&mut fault)
            .expect_err("the injected fault must interrupt finalization");

        assert!(
            paths.tombstone().exists(),
            "a failed rebuild must never remove the tombstone"
        );
    }

    #[test]
    fn tombstone_removal_failure_is_failed_closed_and_explicit_init_retry_recovers() {
        let project = TempProject::new("tombstone-remove-failure");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        stage_interrupted_uninit(&paths);

        let rebuild = begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
            .expect("begin explicit recovery");
        let rebuild = rebuild.open_store().expect("open recovery writer");
        build_graph(&rebuild);
        let error = rebuild
            .finish_with(&mut FailTombstoneRemoval)
            .expect_err("the removal operation itself must fail");
        assert!(
            matches!(
                error,
                RebuildError::RemoveTombstone { ref source, .. }
                    if source.kind() == io::ErrorKind::PermissionDenied
            ),
            "unexpected error: {error}"
        );
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        assert!(paths.tombstone().exists());
        assert!(
            matches!(
                Store::open_for_read(&paths, deadline(), || false),
                Err(StoreError::CurrentTombstoned { .. })
            ),
            "Current+tombstone must stay failed closed, never silently healthy"
        );

        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        assert!(!paths.tombstone().exists());
        Store::open_for_read(&paths, deadline(), || false)
            .expect("an explicit-init retry must recover Current+tombstone residue");
    }

    /// Only an explicit `init` may rebuild under the tombstone. An `init` that
    /// follows an uninit and stops after publishing `building` leaves that
    /// phase beside the tombstone. A reindex or the migration a sync escalates
    /// to would publish Current under the tombstone, which no read accepts
    /// until another `init`, so both refuse before publishing anything.
    #[test]
    fn only_an_explicit_init_rebuilds_under_the_tombstone() {
        let project = TempProject::new("tombstone-building");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        stage_interrupted_uninit(&paths);
        let lease = IndexLease::acquire_exclusive_existing(&paths, deadline(), || false)
            .expect("acquire exclusive to stage the interrupted init");
        publish_index_state(&paths, &lease, StatePhase::Building)
            .expect("the explicit init publishes building");
        drop(lease);
        assert!(matches!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building { .. }
        ));
        let slots = paths.state_slots().map(|slot| std::fs::read(slot).ok());

        let error = begin_full_rebuild(&paths, RebuildKind::Reindex, deadline(), || false)
            .expect_err("a reindex must refuse a namespace under the tombstone");
        assert!(
            matches!(error, RebuildError::TombstoneRequiresExplicitInit { .. }),
            "unexpected error: {error}"
        );

        let lease = IndexLease::acquire_exclusive_existing(&paths, deadline(), || false)
            .expect("acquire exclusive for the sync gate");
        let StoreWriteOpen::FullRebuildRequired(authorization) =
            Store::open_for_write(&paths, lease, StoreWritePurpose::IncrementalSync)
                .expect("the sync gate escalates an interrupted build")
        else {
            panic!("the sync gate must escalate an interrupted build");
        };
        let error = resume_full_rebuild(&paths, authorization)
            .expect_err("a sync migration must refuse a namespace under the tombstone");
        assert!(
            matches!(error, RebuildError::TombstoneRequiresExplicitInit { .. }),
            "unexpected error: {error}"
        );

        assert!(paths.tombstone().exists(), "the tombstone stays");
        assert_eq!(
            paths.state_slots().map(|slot| std::fs::read(slot).ok()),
            slots,
            "a refused rebuild publishes nothing"
        );

        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        assert!(!paths.tombstone().exists());
    }

    #[test]
    fn rebuild_retains_one_exclusive_lease_and_never_reacquires() {
        let project = TempProject::new("lease");
        let paths = project.paths();
        let rebuild = begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
            .expect("begin the rebuild");
        assert!(rebuild.lease.is_exclusive());
        // A competing writer cannot acquire while the rebuild holds the lease,
        // proving the capability is retained rather than released between steps.
        let competing = IndexLease::acquire_exclusive_existing(
            &paths,
            Instant::now() + Duration::from_millis(50),
            || false,
        );
        assert!(
            matches!(competing, Err(IndexLeaseError::TimedOut { .. })),
            "a retained exclusive lease must block a competing writer: {competing:?}"
        );

        let rebuild = rebuild.open_store().expect("open the rebuild target");
        build_graph(&rebuild);
        rebuild.finish().expect("finish the rebuild");

        // Only after the rebuild handle is gone may another writer acquire.
        IndexLease::acquire_exclusive_existing(&paths, deadline(), || false)
            .expect("the lease is released once the finished rebuild is dropped");
    }

    #[test]
    fn explicit_init_accepts_an_existing_config_only_root() {
        let project = TempProject::new("config-only-root");
        let paths = project.paths();
        std::fs::create_dir(paths.current_root()).expect("create config-only root");
        let config = br#"{"extensions":{".myext":"lua"}}"#;
        std::fs::write(paths.extension_config(), config).expect("write project config");

        let rebuild = begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
            .expect("config-only root must admit its first lifecycle lock")
            .open_store()
            .expect("open initial database");
        build_graph(&rebuild);
        rebuild.finish().expect("finish initial rebuild");

        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        assert!(paths.permanent_lock().is_file());
        assert_eq!(
            std::fs::read(paths.extension_config()).expect("read preserved project config"),
            config
        );
    }

    #[test]
    fn concurrent_building_future_and_corrupt_are_never_taken_over() {
        let building = TempProject::new("no-takeover-building");
        let building_paths = building.paths();
        let active = begin_full_rebuild(
            &building_paths,
            RebuildKind::ExplicitInit,
            deadline(),
            || false,
        )
        .expect("start the live builder")
        .open_store()
        .expect("open the live builder database");
        build_graph(&active);
        let building_slot_before = std::fs::read(building_paths.state_slots()[0].clone())
            .expect("snapshot Building state");
        let competing = begin_full_rebuild(
            &building_paths,
            RebuildKind::ExplicitInit,
            Instant::now() + Duration::from_millis(50),
            || false,
        )
        .expect_err("a concurrent builder must retain exclusive authority");
        assert!(
            matches!(
                competing,
                RebuildError::Lease(IndexLeaseError::TimedOut { .. })
            ),
            "unexpected concurrent-Building result: {competing}"
        );
        assert_eq!(
            Store::extraction_status(&building_paths),
            ExtractionStatus::Building {
                built: CURRENT_EXTRACTION_VERSION,
            }
        );
        assert_eq!(
            std::fs::read(building_paths.state_slots()[0].clone()).expect("re-read Building state"),
            building_slot_before,
            "the competing command must not republish or delete Building state"
        );
        assert!(
            building_paths.current_db().is_file(),
            "the competing command must not delete the live builder's database"
        );
        drop(active);

        for label in ["future", "corrupt"] {
            let project = TempProject::new(&format!("no-takeover-{label}"));
            let paths = project.paths();
            run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
            let [slot0, slot1] = paths.state_slots();
            if label == "future" {
                let future = CURRENT_EXTRACTION_VERSION + 1;
                let record = serde_json::json!({
                    "sequence": 100,
                    "storageProtocol": crate::CURRENT_STORAGE_PROTOCOL,
                    "extractionVersion": future,
                    "phase": "current",
                    "projectIdentity": paths.project_identity(),
                    "checksum": crate::checksum_hex(
                        100,
                        crate::CURRENT_STORAGE_PROTOCOL,
                        future,
                        "current",
                        paths.project_identity(),
                    ),
                });
                std::fs::write(&slot0, serde_json::to_vec(&record).unwrap()).unwrap();
            } else {
                std::fs::write(&slot0, b"{ not valid state").unwrap();
            }
            let _ = std::fs::remove_file(&slot1);
            let db_before = std::fs::read(paths.current_db()).expect("snapshot guarded DB");
            let slot_before = std::fs::read(&slot0).expect("snapshot guarded state");

            let error = begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
                .expect_err("Future and Corrupt must fail closed");
            assert!(
                matches!(
                    error,
                    RebuildError::Store(StoreError::StateRejected {
                        status: ExtractionStatus::Future { .. } | ExtractionStatus::Corrupt { .. },
                    })
                ),
                "unexpected {label} result: {error}"
            );
            assert_eq!(
                std::fs::read(paths.current_db()).expect("re-read guarded DB"),
                db_before,
                "{label} database bytes must not be replaced"
            );
            assert_eq!(
                std::fs::read(&slot0).expect("re-read guarded state"),
                slot_before,
                "{label} state bytes must not be replaced"
            );
        }
    }

    #[test]
    fn missing_existing_root_without_a_permanent_lock_begins_rebuild_safely() {
        let project = TempProject::new("lockless");
        let paths = project.paths();
        std::fs::create_dir_all(paths.current_root()).expect("stage a lockless root");

        let rebuild = begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
            .expect("a Missing lockless namespace may begin explicit init");
        assert!(
            paths.permanent_lock().is_file(),
            "takeover must create the permanent lock without replacing the root"
        );
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building {
                built: crate::CURRENT_EXTRACTION_VERSION,
            }
        );
        assert!(
            !paths.current_db().exists(),
            "the authorized prologue must not open SQLite before open_store"
        );
        drop(rebuild);
    }

    /// Take the incremental-sync authorization the way a real sync does: ONE
    /// outer exclusive lease, one classification under it.
    fn incremental_sync_authorization(
        paths: &IndexPaths,
    ) -> Result<crate::connection::StoreWriteAuthorization, StoreError> {
        let lease = IndexLease::acquire_or_create_exclusive(paths, deadline(), || false)
            .expect("acquire the one outer exclusive lease");
        match Store::open_for_write(paths, lease, StoreWritePurpose::IncrementalSync)? {
            StoreWriteOpen::FullRebuildRequired(authorization) => Ok(authorization),
            other => panic!("expected an escalation authorization, got {other:?}"),
        }
    }

    /// A sync that classified `Outdated` escalates through the SAME retained
    /// lease: `resume_full_rebuild` acquires nothing, publishes `phase=building`
    /// before touching the database, and finalizes to a readable `Current`.
    #[test]
    fn resume_full_rebuild_migrates_outdated_under_the_retained_lease() {
        let project = TempProject::new("resume-outdated");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);

        // Stage an OLDER built version through the accepted publisher path, then
        // rewrite only the version field of the authoritative slot.
        let outdated = CURRENT_EXTRACTION_VERSION - 1;
        let record = serde_json::json!({
            "sequence": 99,
            "storageProtocol": crate::CURRENT_STORAGE_PROTOCOL,
            "extractionVersion": outdated,
            "phase": "current",
            "projectIdentity": paths.project_identity(),
            "checksum": crate::checksum_hex(
                99,
                crate::CURRENT_STORAGE_PROTOCOL,
                outdated,
                "current",
                paths.project_identity(),
            ),
        });
        std::fs::write(
            &paths.state_slots()[0],
            serde_json::to_vec(&record).expect("serialize the outdated slot"),
        )
        .expect("stage the outdated slot");
        let _ = std::fs::remove_file(&paths.state_slots()[1]);
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Outdated { built: outdated }
        );

        let authorization =
            incremental_sync_authorization(&paths).expect("Outdated must authorize escalation");
        assert!(
            authorization.retains_exclusive_lease(),
            "the escalation authorization must still own the one outer exclusive lease"
        );
        let rebuild = resume_full_rebuild(&paths, authorization).expect("resume the full rebuild");
        // Publication precedes destruction, so an interruption here is Building.
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building {
                built: CURRENT_EXTRACTION_VERSION,
            }
        );
        assert!(
            !paths.current_db().exists(),
            "the outdated database must be removed after phase=building is durable"
        );
        let rebuild = rebuild.open_store().expect("open the migration writer");
        build_graph(&rebuild);
        rebuild.finish().expect("finalize the migration");

        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        Store::open_for_read(&paths, deadline(), || false)
            .expect("a finalized migration must be readable");
    }

    /// The incremental-sync gate is state-directed: only Missing/Outdated/
    /// Building escalate. A corroborated Current opens the incremental writer,
    /// and an interrupted-uninit namespace is refused outright.
    #[test]
    fn incremental_sync_gate_escalates_only_the_migratable_states() {
        let missing = TempProject::new("gate-missing");
        let missing_paths = missing.paths();
        incremental_sync_authorization(&missing_paths)
            .expect("Missing must authorize escalation, not a row-level update");

        let current = TempProject::new("gate-current");
        let current_paths = current.paths();
        run_successful_rebuild(&current_paths, RebuildKind::ExplicitInit);
        let lease = IndexLease::acquire_or_create_exclusive(&current_paths, deadline(), || false)
            .expect("acquire exclusive over the Current namespace");
        match Store::open_for_write(&current_paths, lease, StoreWritePurpose::IncrementalSync)
            .expect("Current must authorize an incremental writer")
        {
            StoreWriteOpen::Current(_) => {}
            other => panic!("Current must stay incremental, got {other:?}"),
        }

        let building = TempProject::new("gate-building");
        let building_paths = building.paths();
        let begun = begin_full_rebuild(&building_paths, RebuildKind::Reindex, deadline(), || false)
            .expect("stage an interrupted Building namespace");
        drop(begun);
        incremental_sync_authorization(&building_paths)
            .expect("a recoverable Building must authorize escalation");

        let uninit = TempProject::new("gate-uninit");
        let uninit_paths = uninit.paths();
        run_successful_rebuild(&uninit_paths, RebuildKind::ExplicitInit);
        stage_interrupted_uninit(&uninit_paths);
        let error = incremental_sync_authorization(&uninit_paths)
            .expect_err("an uninitialized namespace is reserved for an explicit init");
        assert!(
            matches!(
                error,
                StoreError::WritePurposeRejected {
                    purpose: StoreWritePurpose::IncrementalSync,
                    status: ExtractionStatus::Uninitialized,
                }
            ),
            "unexpected refusal: {error}"
        );
    }

    /// The writer an incremental sync opened over a Current namespace hands
    /// its lease back: the authorization records Current and still owns the
    /// one exclusive lease, and the rebuild it resumes publishes
    /// `phase=building` before it removes the database the sync wrote, then
    /// finalizes to a readable Current.
    #[test]
    fn an_incremental_writer_hands_its_lease_back_for_a_rebuild() {
        let project = TempProject::new("hand-back");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);

        let lease = IndexLease::acquire_or_create_exclusive(&paths, deadline(), || false)
            .expect("acquire the one outer exclusive lease");
        let StoreWriteOpen::Current(store) =
            Store::open_for_write(&paths, lease, StoreWritePurpose::IncrementalSync)
                .expect("a Current namespace opens for an incremental sync")
        else {
            panic!("a Current namespace stays incremental");
        };
        store
            .set_project_metadata("indexed_with_version", "a sync's change")
            .expect("the sync writes before it hands the lease back");
        let authorization = store
            .into_rebuild_authorization()
            .expect("an incremental sync's writer hands its lease back");
        assert_eq!(authorization.status(), &ExtractionStatus::Current);
        assert_eq!(authorization.purpose(), StoreWritePurpose::IncrementalSync);
        assert!(
            authorization.retains_exclusive_lease(),
            "the handed-back authorization owns the one outer exclusive lease"
        );
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);

        let rebuild = resume_full_rebuild(&paths, authorization)
            .expect("the handed-back authorization resumes a rebuild");
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building {
                built: CURRENT_EXTRACTION_VERSION,
            }
        );
        assert!(
            !paths.current_db().exists(),
            "the synced database is removed once phase=building is durable"
        );
        let rebuild = rebuild.open_store().expect("open the rebuild writer");
        build_graph(&rebuild);
        rebuild.finish().expect("finalize the rebuild");
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        let read = Store::open_for_read(&paths, deadline(), || false)
            .expect("the rebuilt namespace is readable");
        assert_eq!(
            read.get_project_metadata("indexed_with_version")
                .expect("read the rebuilt metadata")
                .as_deref(),
            Some("test"),
            "the rebuild replaced what the sync wrote"
        );
    }

    /// Only an incremental sync's writer hands its lease back: a Current
    /// mutation's writer and a read Store are refused, and the namespace
    /// stays as it was.
    #[test]
    fn only_an_incremental_writer_hands_its_lease_back() {
        let project = TempProject::new("hand-back-refused");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        let before = std::fs::read(paths.current_db()).expect("read the Current database bytes");

        let lease = IndexLease::acquire_or_create_exclusive(&paths, deadline(), || false)
            .expect("acquire exclusive");
        let StoreWriteOpen::Current(store) =
            Store::open_for_write(&paths, lease, StoreWritePurpose::CurrentMutation)
                .expect("a Current namespace opens for a mutation")
        else {
            panic!("a Current namespace opens a writer");
        };
        let error = store
            .into_rebuild_authorization()
            .expect_err("a Current mutation's writer is not a sync's");
        assert!(
            matches!(error, StoreError::HandBackNotAuthorized),
            "unexpected refusal: {error}"
        );

        let read = Store::open_for_read(&paths, deadline(), || false).expect("open for read");
        let error = read
            .into_rebuild_authorization()
            .expect_err("a read Store holds no writer's lease");
        assert!(
            matches!(error, StoreError::HandBackNotAuthorized),
            "unexpected refusal: {error}"
        );

        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        assert_eq!(
            std::fs::read(paths.current_db()).expect("re-read the database bytes"),
            before,
            "a refused hand-back changes no database byte"
        );
    }

    /// `resume_full_rebuild` refuses an authorization whose retained status it
    /// did not accept for escalation, so no caller can smuggle a Current or
    /// Uninitialized namespace into a destructive migration: a Current one
    /// resumes only from an incremental sync's writer that handed its lease
    /// back.
    #[test]
    fn resume_full_rebuild_refuses_a_non_migratable_authorization() {
        let project = TempProject::new("resume-refuses");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);

        // A FullRebuild-purpose authorization over a Current namespace is valid
        // for `begin_full_rebuild` but is NOT a sync escalation.
        let lease = IndexLease::acquire_or_create_exclusive(&paths, deadline(), || false)
            .expect("acquire exclusive");
        let authorization =
            match Store::open_for_write(&paths, lease, StoreWritePurpose::FullRebuild)
                .expect("Current authorizes a full rebuild")
            {
                StoreWriteOpen::FullRebuildRequired(authorization) => authorization,
                other => panic!("unexpected open result {other:?}"),
            };
        let before = std::fs::read(paths.current_db()).expect("read the Current database bytes");
        let error = resume_full_rebuild(&paths, authorization)
            .expect_err("a Current authorization must not resume a migration");
        assert!(
            matches!(
                error,
                RebuildError::Store(StoreError::WritePurposeRejected {
                    status: ExtractionStatus::Current,
                    ..
                })
            ),
            "unexpected refusal: {error}"
        );
        assert_eq!(
            std::fs::read(paths.current_db()).expect("re-read the database bytes"),
            before,
            "a refused resume must not change one database byte"
        );
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    }

    #[test]
    fn opening_the_final_writer_consumes_the_unopened_capability() {
        let project = TempProject::new("single-writer");
        let paths = project.paths();
        let rebuild = begin_full_rebuild(&paths, RebuildKind::ExplicitInit, deadline(), || false)
            .expect("begin the rebuild");
        let rebuild = rebuild.open_store().expect("open the one final writer");
        build_graph(&rebuild);
        // `FullRebuild::open_store(self)` consumes the unopened capability. This
        // is a compile-time ownership guarantee: there is no remaining value on
        // which a second open can be invoked.
        drop(rebuild);
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building {
                built: CURRENT_EXTRACTION_VERSION,
            },
            "refusing a second writer must never publish Current"
        );
    }

    type NamespaceSnapshot =
        std::collections::BTreeMap<std::ffi::OsString, (crate::PathIdentity, Option<Vec<u8>>)>;

    /// Every entry of the index root by name: its identity and, except for the
    /// permanent lock (a held lease may lock its bytes) and the sidecars a
    /// live reader owns, its bytes. A refused or already-current automatic
    /// initialization must leave all of it as it was.
    fn namespace_snapshot(paths: &IndexPaths) -> NamespaceSnapshot {
        let db = paths.current_db();
        let identity_only = [
            paths.permanent_lock(),
            database_sidecar_path(&db, "-wal"),
            database_sidecar_path(&db, "-shm"),
        ];
        std::fs::read_dir(paths.current_root())
            .expect("list the index root")
            .map(|entry| {
                let path = entry.expect("read an index root entry").path();
                let identity = crate::PathIdentity::of(&path)
                    .unwrap_or_else(|error| panic!("identify {}: {error}", path.display()));
                let bytes = (!identity_only.contains(&path)).then(|| {
                    std::fs::read(&path)
                        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
                });
                let name = path
                    .file_name()
                    .expect("an entry has a name")
                    .to_os_string();
                (name, (identity, bytes))
            })
            .collect()
    }

    /// Make the first state slot a checksum-valid Current record that `owner`
    /// published and remove the second, as a copy of another project's index
    /// leaves it.
    fn stage_current_slot_owned_by(paths: &IndexPaths, owner: &str) {
        let sequence = 50;
        let record = serde_json::json!({
            "sequence": sequence,
            "storageProtocol": crate::CURRENT_STORAGE_PROTOCOL,
            "extractionVersion": CURRENT_EXTRACTION_VERSION,
            "phase": "current",
            "projectIdentity": owner,
            "checksum": crate::checksum_hex(
                sequence,
                crate::CURRENT_STORAGE_PROTOCOL,
                CURRENT_EXTRACTION_VERSION,
                "current",
                owner,
            ),
        });
        std::fs::write(
            &paths.state_slots()[0],
            serde_json::to_vec(&record).expect("serialize the staged slot"),
        )
        .expect("stage the first state slot");
        let _ = std::fs::remove_file(&paths.state_slots()[1]);
    }

    /// Parks a rebuild at each named checkpoint, still holding its exclusive
    /// lease, until the test releases it. A release that never comes fails the
    /// rebuild instead of hanging the test.
    struct PauseAt {
        checkpoints: &'static [RebuildCheckpoint],
        reached: std::sync::mpsc::Sender<RebuildCheckpoint>,
        release: std::sync::mpsc::Receiver<()>,
    }

    impl RebuildFault for PauseAt {
        fn at(&mut self, checkpoint: RebuildCheckpoint) -> io::Result<()> {
            if self.checkpoints.contains(&checkpoint) {
                self.reached.send(checkpoint).map_err(io::Error::other)?;
                self.release
                    .recv_timeout(Duration::from_secs(60))
                    .map_err(io::Error::other)?;
            }
            Ok(())
        }
    }

    /// Both Missing shapes: no index root at all, and the empty root a failed
    /// daemon start leaves, which the rebuild gives its permanent lock.
    #[test]
    fn auto_init_builds_a_missing_namespace_and_publishes_current() {
        for empty_root in [false, true] {
            let project = TempProject::new("auto-init-missing");
            let paths = project.paths();
            if empty_root {
                std::fs::create_dir(paths.current_root()).expect("stage the empty root");
            }
            assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Missing);

            let rebuild = begin_full_rebuild(&paths, RebuildKind::AutoInit, deadline(), || false)
                .unwrap_or_else(|error| {
                    panic!("empty_root={empty_root}: auto-init must build Missing: {error}")
                });
            assert_eq!(rebuild.kind(), RebuildKind::AutoInit);
            assert_eq!(
                Store::extraction_status(&paths),
                ExtractionStatus::Building {
                    built: CURRENT_EXTRACTION_VERSION
                },
                "empty_root={empty_root}"
            );
            let rebuild = rebuild.open_store().expect("open the auto-init writer");
            build_graph(&rebuild);
            rebuild.finish().expect("finish the auto-init rebuild");

            assert_eq!(
                Store::extraction_status(&paths),
                ExtractionStatus::Current,
                "empty_root={empty_root}"
            );
            assert!(paths.permanent_lock().is_file());
            assert!(!paths.tombstone().exists(), "auto-init writes no tombstone");
            assert!(sidecars(&paths).is_empty(), "{:?}", sidecars(&paths));
            let store = Store::open_for_read(&paths, deadline(), || false)
                .expect("the auto-init index is readable through the state gate");
            assert_eq!(
                store
                    .get_project_metadata("indexed_with_version")
                    .expect("read the built row"),
                Some("test".to_string())
            );
        }
    }

    /// Another process built the namespace between the session's look and this
    /// rebuild's lease: the answer is AlreadyCurrent, not a refusal, and no
    /// byte changes. A live reader's `-wal`/`-shm` do not change the answer.
    #[test]
    fn auto_init_reports_a_current_namespace_already_current_and_changes_nothing() {
        let project = TempProject::new("auto-init-current");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        assert!(sidecars(&paths).is_empty(), "{:?}", sidecars(&paths));
        let before = namespace_snapshot(&paths);
        let error = begin_full_rebuild(&paths, RebuildKind::AutoInit, deadline(), || false)
            .expect_err("auto-init must not rebuild a Current namespace");
        assert!(
            matches!(error, RebuildError::AlreadyCurrent { .. }),
            "unexpected error: {error}"
        );
        assert_eq!(
            namespace_snapshot(&paths),
            before,
            "auto-init changed bytes"
        );

        // An MCP session holds a reader open for its whole life; reading
        // through it keeps a write-ahead log and shared memory beside the
        // database.
        let reader =
            rusqlite::Connection::open(paths.current_db()).expect("open a live reader connection");
        reader
            .query_row("SELECT count(*) FROM project_metadata", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("read through the live reader");
        assert!(
            !sidecars(&paths).is_empty(),
            "the live reader must keep a sidecar beside the database"
        );
        let before = namespace_snapshot(&paths);
        // A reindex's gate refuses those sidecars; auto-init corroborates the
        // database the way an incremental sync does.
        let reindex = begin_full_rebuild(&paths, RebuildKind::Reindex, deadline(), || false)
            .expect_err("a reindex refuses a Current database with sidecars");
        assert!(
            matches!(
                reindex,
                RebuildError::Store(StoreError::CurrentWithDatabaseSidecar { .. })
            ),
            "unexpected reindex error: {reindex}"
        );
        let error = begin_full_rebuild(&paths, RebuildKind::AutoInit, deadline(), || false)
            .expect_err("auto-init must not rebuild a Current namespace a reader has open");
        assert!(
            matches!(error, RebuildError::AlreadyCurrent { .. }),
            "unexpected error: {error}"
        );
        assert_eq!(
            namespace_snapshot(&paths),
            before,
            "auto-init changed bytes beside a live reader"
        );
        drop(reader);
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    }

    /// The lockless takeover creates the permanent lock before it holds the
    /// lock's kernel lock. Another builder that takes the lock in between and
    /// publishes Current leaves auto-init nothing to build; every other rebuild
    /// still refuses the changed state.
    #[test]
    fn auto_init_lockless_takeover_that_finds_current_reports_already_current() {
        for kind in [RebuildKind::AutoInit, RebuildKind::Reindex] {
            let project = TempProject::new("auto-init-lockless-current");
            let paths = project.paths();
            std::fs::create_dir(paths.current_root()).expect("stage the empty root");
            let mut built = None;
            let outcome = begin_full_rebuild(&paths, kind, deadline(), || {
                // The first check after the permanent lock exists comes before
                // this rebuild's first attempt to lock it.
                if built.is_none() && paths.permanent_lock().exists() {
                    run_successful_rebuild(&paths, RebuildKind::AutoInit);
                    built = Some(namespace_snapshot(&paths));
                }
                false
            });
            let built =
                built.expect("another builder ran between lock creation and the kernel lock");
            let error = outcome.expect_err("the namespace another builder built is not rebuilt");
            match kind {
                RebuildKind::AutoInit => assert!(
                    matches!(error, RebuildError::AlreadyCurrent { .. }),
                    "unexpected auto-init error: {error}"
                ),
                _ => assert!(
                    matches!(
                        error,
                        RebuildError::LocklessTakeoverStateChanged {
                            status: ExtractionStatus::Current,
                            ..
                        }
                    ),
                    "unexpected {kind:?} error: {error}"
                ),
            }
            assert_eq!(namespace_snapshot(&paths), built, "{kind:?} changed bytes");
        }
    }

    /// `uninit --force` leaves the tombstone so nothing but an explicit `init`
    /// brings the index back; auto-init is not that `init`.
    #[test]
    fn auto_init_refuses_the_uninit_tombstone_and_keeps_it() {
        let project = TempProject::new("auto-init-tombstone");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        crate::uninit::uninit_index(&paths, deadline(), || false).expect("uninit the index");
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Uninitialized
        );
        assert!(paths.tombstone().exists());
        let before = namespace_snapshot(&paths);
        let error = begin_full_rebuild(&paths, RebuildKind::AutoInit, deadline(), || false)
            .expect_err("auto-init must refuse an uninitialized namespace");
        assert!(
            matches!(
                error,
                RebuildError::UninitializedRequiresExplicitInit { .. }
            ),
            "unexpected error: {error}"
        );
        assert_eq!(
            namespace_snapshot(&paths),
            before,
            "auto-init changed bytes"
        );

        // An init after the uninit that stopped once it published building
        // leaves that phase beside the tombstone.
        let interrupted = begin_full_rebuild_with(
            &paths,
            RebuildKind::ExplicitInit,
            deadline(),
            || false,
            &mut FailAt(RebuildCheckpoint::BuildingPublished),
        )
        .expect_err("the injected fault interrupts the init");
        assert!(
            matches!(interrupted, RebuildError::Interrupted { .. }),
            "{interrupted}"
        );
        assert!(matches!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building { .. }
        ));
        let before = namespace_snapshot(&paths);
        let error = begin_full_rebuild(&paths, RebuildKind::AutoInit, deadline(), || false)
            .expect_err("auto-init must refuse a namespace under the tombstone");
        assert!(
            matches!(error, RebuildError::TombstoneRequiresExplicitInit { .. }),
            "unexpected error: {error}"
        );
        assert_eq!(
            namespace_snapshot(&paths),
            before,
            "auto-init changed bytes"
        );
        assert!(paths.tombstone().exists(), "the tombstone stays");
    }

    /// A build that did not finish is either running or left behind; either
    /// way auto-init leaves it to the process that owns it or to an explicit
    /// `init`. That holds for a first build and for a reindex of a Current
    /// index stopped before its database was removed.
    #[test]
    fn auto_init_refuses_an_interrupted_build_before_changing_a_byte() {
        for over_current in [false, true] {
            let project = TempProject::new("auto-init-building");
            let paths = project.paths();
            let kind = if over_current {
                run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
                RebuildKind::Reindex
            } else {
                RebuildKind::ExplicitInit
            };
            let interrupted = begin_full_rebuild_with(
                &paths,
                kind,
                deadline(),
                || false,
                &mut FailAt(RebuildCheckpoint::BuildingPublished),
            )
            .expect_err("the injected fault interrupts the build");
            assert!(
                matches!(interrupted, RebuildError::Interrupted { .. }),
                "{interrupted}"
            );
            assert_eq!(
                paths.current_db().exists(),
                over_current,
                "the interrupted reindex keeps the database it was replacing"
            );
            let before = namespace_snapshot(&paths);
            let error = begin_full_rebuild(&paths, RebuildKind::AutoInit, deadline(), || false)
                .expect_err("auto-init must refuse a Building namespace");
            assert!(
                matches!(
                    error,
                    RebuildError::AutoInitRequiresMissing {
                        status: ExtractionStatus::Building {
                            built: CURRENT_EXTRACTION_VERSION
                        },
                        ..
                    }
                ),
                "over_current={over_current}: unexpected error: {error}"
            );
            assert_eq!(
                namespace_snapshot(&paths),
                before,
                "over_current={over_current}: auto-init changed bytes"
            );
        }
    }

    /// The state of a moved or copied project names another owner. An
    /// explicit `init` removes those slots and rebuilds; auto-init leaves them.
    #[test]
    fn auto_init_refuses_owner_mismatched_state_that_explicit_init_replaces() {
        let project = TempProject::new("auto-init-owner-mismatch");
        let paths = project.paths();
        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        let foreign_owner = "b".repeat(paths.project_identity().len());
        stage_current_slot_owned_by(&paths, &foreign_owner);
        assert!(matches!(
            Store::extraction_status(&paths),
            ExtractionStatus::Corrupt {
                reason: CorruptReason::OwnerMismatch { .. }
            }
        ));
        let before = namespace_snapshot(&paths);
        let error = begin_full_rebuild(&paths, RebuildKind::AutoInit, deadline(), || false)
            .expect_err("auto-init must refuse another owner's state");
        assert!(
            matches!(
                error,
                RebuildError::Store(StoreError::StateRejected {
                    status: ExtractionStatus::Corrupt {
                        reason: CorruptReason::OwnerMismatch { .. }
                    }
                })
            ),
            "unexpected error: {error}"
        );
        assert_eq!(
            namespace_snapshot(&paths),
            before,
            "auto-init removed or changed another owner's state"
        );

        run_successful_rebuild(&paths, RebuildKind::ExplicitInit);
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    }

    /// Missing state beside residue is not an empty namespace: a database file
    /// an explicit `init` would replace, or the tombstone. Auto-init refuses
    /// it, and in a root without its permanent lock it refuses before it
    /// creates the lock, so the refusal leaves the root as it found it.
    #[test]
    fn auto_init_refuses_residue_beside_missing_state_before_creating_the_lock() {
        for (shape, with_lock, residue) in [
            ("locked root, stray database", true, "database"),
            ("lockless root, stray database", false, "database"),
            ("lockless root, tombstone", false, "tombstone"),
        ] {
            let project = TempProject::new("auto-init-residue");
            let paths = project.paths();
            if with_lock {
                drop(
                    IndexLease::create_exclusive(&paths, deadline(), || false)
                        .expect("stage a locked empty namespace"),
                );
            } else {
                std::fs::create_dir(paths.current_root()).expect("stage the empty root");
            }
            let (path, bytes): (PathBuf, &[u8]) = if residue == "database" {
                (paths.current_db(), b"not this namespace's database")
            } else {
                (paths.tombstone(), b"uninitialized")
            };
            std::fs::write(&path, bytes).expect("stage the residue");
            assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Missing);
            let before = namespace_snapshot(&paths);

            let error = begin_full_rebuild(&paths, RebuildKind::AutoInit, deadline(), || false)
                .expect_err("auto-init must refuse residue beside Missing state");
            if residue == "database" {
                assert!(
                    matches!(
                        error,
                        RebuildError::Store(StoreError::MissingStateWithDatabase { .. })
                    ),
                    "{shape}: unexpected error: {error}"
                );
            } else {
                assert!(
                    matches!(error, RebuildError::TombstoneRequiresExplicitInit { .. }),
                    "{shape}: unexpected error: {error}"
                );
            }
            assert_eq!(
                namespace_snapshot(&paths),
                before,
                "{shape}: auto-init changed the root"
            );
        }
    }

    /// Two sessions that both found the namespace Missing each start an
    /// auto-init. The second waits for the lease the first holds while it
    /// builds, then finds Current: the namespace is built exactly once.
    #[test]
    fn concurrent_auto_inits_of_one_missing_namespace_build_it_exactly_once() {
        use std::sync::mpsc;

        let wait = Duration::from_secs(60);
        let project = TempProject::new("auto-init-concurrent");
        let paths = project.paths();
        let (reached_tx, reached) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let first_paths = paths.clone();
        let first = std::thread::spawn(move || {
            let mut pause = PauseAt {
                checkpoints: &[
                    RebuildCheckpoint::BuildingPublished,
                    RebuildCheckpoint::AfterTombstoneRemoval,
                ],
                reached: reached_tx,
                release: release_rx,
            };
            let rebuild = begin_full_rebuild_with(
                &first_paths,
                RebuildKind::AutoInit,
                deadline(),
                || false,
                &mut pause,
            )?;
            let rebuild = rebuild.open_store()?;
            build_graph(&rebuild);
            rebuild.finish_with(&mut pause)
        });
        assert_eq!(
            reached
                .recv_timeout(wait)
                .expect("the first auto-init publishes building"),
            RebuildCheckpoint::BuildingPublished
        );

        let (waiting_tx, waiting) = mpsc::channel();
        let second_paths = paths.clone();
        let second = std::thread::spawn(move || {
            let mut checks = 0_u32;
            let lease_deadline = Instant::now() + wait;
            begin_full_rebuild(&second_paths, RebuildKind::AutoInit, lease_deadline, || {
                // Acquisition checks once on entry and once before each
                // attempt; its third check follows an attempt that found the
                // lock held.
                checks += 1;
                if checks == 3 {
                    let _ = waiting_tx.send(());
                }
                false
            })
            .map(|_| ())
        });
        waiting
            .recv_timeout(wait)
            .expect("the second auto-init waits for the first's lease");
        release.send(()).expect("let the first auto-init build");
        assert_eq!(
            reached
                .recv_timeout(wait)
                .expect("the first auto-init publishes current"),
            RebuildCheckpoint::AfterTombstoneRemoval
        );
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        let built = namespace_snapshot(&paths);
        release
            .send(())
            .expect("let the first auto-init release its lease");

        first
            .join()
            .expect("join the first auto-init")
            .expect("the first auto-init builds the namespace");
        let error = second
            .join()
            .expect("join the second auto-init")
            .expect_err("the second auto-init must not build again");
        assert!(
            matches!(error, RebuildError::AlreadyCurrent { .. }),
            "unexpected error: {error}"
        );
        assert_eq!(
            namespace_snapshot(&paths),
            built,
            "the namespace was built more than once"
        );
        Store::open_for_read(&paths, deadline(), || false)
            .expect("the namespace the first auto-init built is readable");
    }

    /// No database file or sidecar and no state slot in the namespace of
    /// `paths`: neither `building` nor `current` was published.
    fn assert_no_index_written(paths: &IndexPaths, context: &str) {
        assert!(
            !paths.current_db().exists(),
            "{context}: no database may be written"
        );
        assert!(
            sidecars(paths).is_empty(),
            "{context}: {:?}",
            sidecars(paths)
        );
        for slot in paths.state_slots() {
            assert!(
                std::fs::symlink_metadata(&slot).is_err(),
                "{context}: no state may be published, but {} exists",
                slot.display()
            );
        }
        assert_eq!(
            Store::extraction_status(paths),
            ExtractionStatus::Missing,
            "{context}"
        );
    }

    /// An automatic initialization told that the MCP session checked another
    /// folder writes no index; told the folder it builds, it builds it.
    #[test]
    fn auto_init_builds_only_the_folder_the_session_checked() {
        let project = TempProject::new("auto-init-checked");
        let other = TempProject::new("auto-init-checked-other");
        let paths = project.paths();

        let error = begin_auto_init_rebuild(
            &paths,
            other.paths().project_identity(),
            None,
            deadline(),
            || false,
        )
        .expect_err("auto-init must not build a folder the session did not check");
        assert!(
            matches!(error, RebuildError::NotTheCheckedProject { .. }),
            "unexpected error: {error}"
        );
        assert!(
            error
                .to_string()
                .contains("is not the folder the MCP session checked"),
            "{error}"
        );
        assert_no_index_written(&paths, "another folder's identity");
        assert!(
            std::fs::symlink_metadata(other.paths().current_root()).is_err(),
            "nothing is created in the folder the session checked"
        );

        let rebuild =
            begin_auto_init_rebuild(&paths, paths.project_identity(), None, deadline(), || false)
                .expect("auto-init builds the folder the session checked");
        let rebuild = rebuild.open_store().expect("open the auto-init writer");
        build_graph(&rebuild);
        rebuild.finish().expect("finish the auto-init rebuild");
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    }

    /// `error` refuses the folder the session checked and names `folder`.
    fn assert_names(error: &RebuildError, folder: &std::path::Path) {
        let RebuildError::NotTheCheckedProject { path } = error else {
            panic!("unexpected error: {error}");
        };
        assert_eq!(path, folder, "the folder the error names: {error}");
    }

    /// The folder the session checked is gone by the time the rebuild checks
    /// it, so its path resolves to nothing: the error names the folder as the
    /// build resolved it, and nothing is created.
    #[test]
    fn auto_init_names_the_checked_folder_once_it_no_longer_resolves() {
        let parent = TempProject::new("auto-init-gone");
        let checked = parent.0.join("app");
        std::fs::create_dir(&checked).expect("create the checked folder");
        let paths = IndexPaths::resolve(&checked, None).expect("resolve the checked folder");
        std::fs::rename(&checked, parent.0.join("app.orig")).expect("move the checked folder");

        let error =
            begin_auto_init_rebuild(&paths, paths.project_identity(), None, deadline(), || false)
                .expect_err("auto-init must not build a folder that is gone");
        assert_names(&error, paths.project());
        assert!(
            std::fs::symlink_metadata(parent.0.join("app.orig").join(".codegraph")).is_err(),
            "nothing is created in the folder the session checked"
        );
    }

    /// The folder the session checked was replaced by a link to another folder
    /// after the build resolved its paths and before it took the lease, as
    /// another local user who can write its parent could do. The other folder
    /// holds an index directory with its lock and no state, where a lease
    /// could be taken; resolved again, the paths name the other folder, and
    /// nothing is written in it.
    #[cfg(unix)]
    #[test]
    fn auto_init_builds_nothing_in_a_folder_replaced_by_a_link_before_its_lease() {
        let parent = TempProject::new("auto-init-replaced");
        let checked = parent.0.join("app");
        let elsewhere = parent.0.join("notes");
        std::fs::create_dir(&checked).expect("create the checked folder");
        std::fs::create_dir(&elsewhere).expect("create the other folder");
        let paths = IndexPaths::resolve(&checked, None).expect("resolve the checked folder");
        let elsewhere_paths =
            IndexPaths::resolve(&elsewhere, None).expect("resolve the other folder");
        drop(
            IndexLease::create_exclusive(&elsewhere_paths, deadline(), || false)
                .expect("give the other folder an index directory with its lock"),
        );
        assert_eq!(
            Store::extraction_status(&elsewhere_paths),
            ExtractionStatus::Missing
        );
        std::fs::rename(&checked, parent.0.join("app.orig")).expect("move the checked folder");
        std::os::unix::fs::symlink(&elsewhere, &checked).expect("link its name elsewhere");

        let error =
            begin_auto_init_rebuild(&paths, paths.project_identity(), None, deadline(), || false)
                .expect_err("auto-init must not build the folder the link leads to");
        assert_names(&error, elsewhere_paths.project());
        assert_no_index_written(&elsewhere_paths, "the folder the link leads to");
        assert!(
            std::fs::symlink_metadata(parent.0.join("app.orig").join(".codegraph")).is_err(),
            "nothing is created in the folder the session checked"
        );
    }

    /// The parent of the folder the session checked was replaced by a link
    /// to another directory after the build resolved its paths, so the same
    /// path now leads to another folder of the same name, one with no index
    /// directory. Nothing is created there: no index directory, lock or
    /// `.gitignore`.
    #[cfg(unix)]
    #[test]
    fn auto_init_creates_nothing_in_a_folder_a_parent_replaced_by_a_link_leads_to() {
        let parent = TempProject::new("auto-init-parent-replaced");
        let team = parent.0.join("team");
        let checked = team.join("app");
        let elsewhere = parent.0.join("other").join("app");
        std::fs::create_dir_all(&checked).expect("create the checked folder");
        std::fs::create_dir_all(&elsewhere).expect("create the other folder");
        let paths = IndexPaths::resolve(&checked, None).expect("resolve the checked folder");
        std::fs::rename(&team, parent.0.join("team.orig")).expect("move the checked parent");
        std::os::unix::fs::symlink(parent.0.join("other"), &team)
            .expect("link the parent's name elsewhere");

        let error =
            begin_auto_init_rebuild(&paths, paths.project_identity(), None, deadline(), || false)
                .expect_err("auto-init must not build the folder the link leads to");
        assert_names(
            &error,
            &elsewhere
                .canonicalize()
                .expect("canonicalize the other folder"),
        );
        assert!(
            std::fs::symlink_metadata(elsewhere.join(".codegraph")).is_err(),
            "nothing may be created in the folder the link leads to"
        );
        assert!(
            std::fs::symlink_metadata(parent.0.join("team.orig/app/.codegraph")).is_err(),
            "nothing is created in the folder the session checked"
        );
    }

    /// The project folder was moved away after its paths were resolved, and
    /// a new folder was made at its path. A full rebuild of every kind that
    /// would create a new index there refuses before it creates anything, in
    /// the new folder or the moved one. Runs on every platform.
    #[test]
    fn a_rebuild_creates_no_index_in_a_folder_made_where_the_resolved_one_was() {
        for kind in [
            RebuildKind::ExplicitInit,
            RebuildKind::Reindex,
            RebuildKind::AutoInit,
        ] {
            let parent = TempProject::new("rebuild-replaced-project");
            let resolved = parent.0.join("app");
            let moved = parent.0.join("app.orig");
            std::fs::create_dir(&resolved).expect("create the project folder");
            let paths = IndexPaths::resolve(&resolved, None).expect("resolve the project folder");
            std::fs::rename(&resolved, &moved).expect("move the resolved project folder away");
            std::fs::create_dir(&resolved).expect("make a new folder at its path");

            let outcome = begin_full_rebuild(&paths, kind, deadline(), || false);

            assert!(
                std::fs::symlink_metadata(resolved.join(".codegraph")).is_err(),
                "{kind:?}: nothing may be created in the folder made at the resolved path"
            );
            assert!(
                std::fs::symlink_metadata(moved.join(".codegraph")).is_err(),
                "{kind:?}: nothing may be created in the moved folder either"
            );
            let error = outcome.expect_err("the rebuild of a replaced project folder must fail");
            if kind == RebuildKind::AutoInit {
                // An automatic initialization names the folder the path
                // leads to now: the new one.
                assert_names(
                    &error,
                    &resolved
                        .canonicalize()
                        .expect("canonicalize the new folder"),
                );
            } else {
                assert!(
                    matches!(
                        &error,
                        RebuildError::Lease(IndexLeaseError::ProjectReplaced { path })
                            if path == paths.project()
                    ),
                    "{kind:?}: unexpected error: {error}"
                );
            }
        }
    }

    /// The sorted names in `dir`.
    fn names_in(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("list the index directory")
            .map(|entry| {
                entry
                    .expect("read an index directory entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// The project folder, holding an index directory with no lock and no
    /// state, was moved away after the rebuild compared it for the last time
    /// before its lease, and a new folder with such an index directory was
    /// made at its path. Taking the lease adds no lock to the new folder's
    /// index directory, nor to the moved one, for every kind of rebuild. The
    /// lease's first cancellation check, which comes after those comparisons
    /// and before the lock is looked for, makes the swap. Runs on every
    /// platform.
    #[test]
    fn a_rebuild_takes_over_no_index_directory_in_a_folder_made_where_the_resolved_one_was() {
        for kind in [
            RebuildKind::ExplicitInit,
            RebuildKind::Reindex,
            RebuildKind::AutoInit,
        ] {
            let parent = TempProject::new("rebuild-replaced-lockless");
            let resolved = parent.0.join("app");
            let moved = parent.0.join("app.orig");
            std::fs::create_dir_all(resolved.join(".codegraph"))
                .expect("create the project's lockless index directory");
            let paths = IndexPaths::resolve(&resolved, None).expect("resolve the project folder");
            let mut replaced = false;
            let cancelled = || {
                if !replaced {
                    std::fs::rename(&resolved, &moved).expect("move the project folder away");
                    std::fs::create_dir_all(resolved.join(".codegraph"))
                        .expect("make a new folder with a lockless index directory");
                    replaced = true;
                }
                false
            };
            let outcome = match kind {
                RebuildKind::AutoInit => begin_auto_init_rebuild(
                    &paths,
                    paths.project_identity(),
                    None,
                    deadline(),
                    cancelled,
                ),
                _ => begin_full_rebuild(&paths, kind, deadline(), cancelled),
            };

            assert!(replaced, "{kind:?}: the lease checked for cancellation");
            assert!(
                names_in(&resolved.join(".codegraph")).is_empty(),
                "{kind:?}: nothing may be created in the new folder's index directory: {:?}",
                names_in(&resolved.join(".codegraph"))
            );
            assert!(
                names_in(&moved.join(".codegraph")).is_empty(),
                "{kind:?}: nothing may be created in the moved folder's index directory either"
            );
            let error = outcome.expect_err("the rebuild of a replaced project folder must fail");
            if kind == RebuildKind::AutoInit {
                // An automatic initialization names the folder the path
                // leads to now: the new one.
                assert_names(
                    &error,
                    &resolved
                        .canonicalize()
                        .expect("canonicalize the new folder"),
                );
            } else {
                assert!(
                    matches!(
                        &error,
                        RebuildError::Lease(IndexLeaseError::ProjectReplaced { path })
                            if path == paths.project()
                    ),
                    "{kind:?}: unexpected error: {error}"
                );
            }
        }
    }

    /// The parent of the folder the session checked became a link to another
    /// tree after the build compared the folder for the last time before its
    /// lease, and the other tree's folder of the same name holds an index
    /// directory with only `config.toml`: no lock and no state, which the
    /// lease takes over. No lock is added there, nor in the folder the
    /// session checked.
    #[cfg(unix)]
    #[test]
    fn auto_init_adds_no_lock_where_a_parent_replaced_before_its_takeover_leads() {
        let parent = TempProject::new("auto-init-takeover-relinked");
        let team = parent.0.join("team");
        let checked = team.join("app");
        let other = parent.0.join("other");
        let elsewhere = other.join("app");
        for folder in [&checked, &elsewhere] {
            std::fs::create_dir_all(folder.join(".codegraph")).expect("create an index directory");
            std::fs::write(
                folder.join(".codegraph/config.toml"),
                "[app]\nname = \"app\"\n",
            )
            .expect("write its config.toml");
        }
        let paths = IndexPaths::resolve(&checked, None).expect("resolve the checked folder");
        let mut replaced = false;
        let outcome =
            begin_auto_init_rebuild(&paths, paths.project_identity(), None, deadline(), || {
                if !replaced {
                    std::fs::rename(&team, parent.0.join("team.orig"))
                        .expect("move the checked parent");
                    std::os::unix::fs::symlink(&other, &team)
                        .expect("link the parent's name elsewhere");
                    replaced = true;
                }
                false
            });

        assert!(replaced, "the lease checked for cancellation");
        assert_eq!(
            names_in(&elsewhere.join(".codegraph")),
            ["config.toml"],
            "no lock may be added in the folder the link leads to"
        );
        assert_eq!(
            names_in(&parent.0.join("team.orig/app/.codegraph")),
            ["config.toml"],
            "no lock may be added in the folder the session checked"
        );
        let error = outcome.expect_err("auto-init must not build the folder the link leads to");
        assert_names(
            &error,
            &elsewhere
                .canonicalize()
                .expect("canonicalize the other folder"),
        );
    }
}
