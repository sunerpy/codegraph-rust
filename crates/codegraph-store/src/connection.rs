use std::path::{Path, PathBuf};
use std::time::Instant;

use codegraph_core::IndexPaths;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::database_binding;
use crate::migrations;
use crate::queries::NodeScans;
use crate::{
    CURRENT_EXTRACTION_VERSION, EXTRACTION_VERSION_KEY, ExtractionStatus, IndexLease,
    IndexLeaseError, IndexLeaseValidationError, IndexStateClassification, NAMESPACE_BINDING_KEY,
    ReplacedReason, StatePublishError, classify,
};

/// Bounded budget for the ONE exclusive acquisition of a stale-sidecar
/// recovery ([`Store::recover_stale_current_sidecars`]): the one attempted
/// before the strict daemon-startup read gate, `index` and `sync`, and the one
/// a running daemon attempts when the read gate refuses a read of its own
/// project for a sidecar. The running daemon's recovery
/// ([`Store::recover_sidecars_for_refused_read`]) also stops waiting for
/// SQLite's locks when the same budget ends.
///
/// Deliberately much shorter than a rebuild's lease timeout: this acquisition
/// is a best-effort repair on a latency-critical path (a daemon starting, or a
/// tool call waiting for its answer), and the ONLY legitimate reason it cannot
/// be taken is that another cooperating holder (a live reader or writer) owns
/// the namespace — in which case there is nothing to recover and the caller
/// must proceed to its unchanged verdict immediately instead of stalling behind
/// a long-lived MCP reader's shared lease.
pub const STALE_SIDECAR_RECOVERY_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// What a running daemon's stale-sidecar recovery for a refused read
/// ([`Store::recover_sidecars_for_refused_read`]) did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarRecovery {
    /// It folded the log back, and SQLite removed `-wal` and `-shm` as the
    /// recovering connection closed.
    Folded,
    /// It folded nothing because neither sidecar was there any more: another
    /// connection removed them first, such as a concurrent recovery's or a
    /// sync's that closed last. It looks before it takes the exclusive index
    /// lease, once it holds it, and once its wait for it has ended.
    NoSidecar,
    /// It folded nothing and a sidecar may still be there, or it folded the
    /// log and a sidecar is still there after the close; see
    /// [`Store::recover_stale_current_sidecars`] for when.
    Declined,
}

/// How long a write-capable connection waits for SQLite's locks while it is
/// configured, before anything is written.
#[derive(Debug, Clone, Copy)]
enum LockWait {
    /// SQLite's ordinary wait ([`configure_connection`]).
    Ordinary,
    /// Until this instant at most, none once it has passed. Only a
    /// stale-sidecar recovery for a refused read waits so: a lock still held
    /// then is another connection's, one that has the database open, and the
    /// recovery reports [`StoreError::DatabaseInUse`] rather than a
    /// configuration failure.
    Until(Instant),
}

/// Why a `Current` state slot could not be corroborated against the SQLite
/// extraction stamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractionStampIssue {
    /// The store-owned metadata key is absent.
    Missing,
    /// The stored value is not a canonical decimal `u64`.
    Malformed { found: String },
    /// The stored decimal version differs from this binary's version.
    Mismatch { expected: u64, found: u64 },
}

impl std::fmt::Display for ExtractionStampIssue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(
                formatter,
                "metadata key {EXTRACTION_VERSION_KEY:?} is missing"
            ),
            Self::Malformed { found } => write!(
                formatter,
                "metadata key {EXTRACTION_VERSION_KEY:?} is not a decimal extraction version: {found:?}"
            ),
            Self::Mismatch { expected, found } => write!(
                formatter,
                "metadata key {EXTRACTION_VERSION_KEY:?} records extraction version {found}, expected {expected}"
            ),
        }
    }
}

/// Explicit authorization requested from [`Store::open_for_write`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreWritePurpose {
    /// Mutate an already-current, corroborated database.
    CurrentMutation,
    /// Retain exclusive authority for a later destructive full rebuild or
    /// explicit init recovery. This slice does not perform that rebuild.
    FullRebuild,
    /// One incremental sync that must CLASSIFY BEFORE MUTATING A ROW. A
    /// corroborated `Current` namespace is opened for ordinary incremental
    /// mutation; `Missing`, `Outdated`, and a recoverable `Building` instead
    /// return the lease-retaining full-rebuild authorization so the caller
    /// escalates to a forced migration under the SAME exclusive lease. An
    /// interrupted-`uninit` namespace stays reserved for an explicit `init`.
    IncrementalSync,
    /// Retain exclusive authority for a new uninit or an interrupted-uninit
    /// continuation. Only `Current`, recoverable `Building`, or
    /// `Uninitialized` may issue this capability.
    UninitContinuation,
    /// Fold a PREVIOUS owner's un-checkpointed write-ahead log back into the
    /// main database file of an otherwise fully corroborated `Current`
    /// namespace, so the sidecar-free artifact shape the read gate requires is
    /// restored instead of the namespace staying permanently unreadable. Only
    /// [`Store::recover_stale_current_sidecars`] issues this purpose, and only
    /// `Current` may authorize it. Before anything is written its connection
    /// proves no other one has the database open; while another may, the
    /// open fails with [`StoreError::DatabaseInUse`] and nothing has changed.
    StaleSidecarRecovery,
}

impl std::fmt::Display for StoreWritePurpose {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::CurrentMutation => "current mutation",
            Self::FullRebuild => "full rebuild",
            Self::IncrementalSync => "incremental sync",
            Self::UninitContinuation => "uninit continuation",
            Self::StaleSidecarRecovery => "stale sidecar recovery",
        })
    }
}

/// Opaque exclusive capability returned when state requires a later lifecycle
/// operation rather than an immediate SQLite open.
#[derive(Debug)]
pub struct StoreWriteAuthorization {
    pub(crate) status: ExtractionStatus,
    pub(crate) purpose: StoreWritePurpose,
    pub(crate) lease: IndexLease,
}

impl StoreWriteAuthorization {
    /// The under-lease state that authorized this lifecycle operation.
    #[must_use]
    pub fn status(&self) -> &ExtractionStatus {
        &self.status
    }

    /// The narrow lifecycle purpose this capability authorizes.
    #[must_use]
    pub fn purpose(&self) -> StoreWritePurpose {
        self.purpose
    }

    /// Whether the opaque authorization still owns an exclusive lease.
    #[must_use]
    pub fn retains_exclusive_lease(&self) -> bool {
        self.lease.is_exclusive()
    }

    /// Clone the retained capability for a lifecycle operation this
    /// authorization already authorizes. A clone NEVER unlocks (only the final
    /// owner does), so handing one to the rebuild layer keeps the ONE outer
    /// exclusive lease alive instead of releasing and reacquiring it.
    pub(crate) fn clone_lease(&self) -> IndexLease {
        self.lease.clone()
    }
}

/// Result of a state-gated writer open.
#[derive(Debug)]
pub enum StoreWriteOpen {
    /// A corroborated Current database is open for ordinary mutation.
    Current(Box<Store>),
    /// SQLite was not opened; a later full-rebuild API must consume this opaque
    /// authorization while its exclusive lease remains alive.
    FullRebuildRequired(StoreWriteAuthorization),
    /// SQLite was not opened; a later uninit-continuation API must consume this
    /// opaque authorization while its exclusive lease remains alive.
    UninitContinuation(StoreWriteAuthorization),
}

/// Typed status probe returned by [`Store::open_for_status`].
#[derive(Debug)]
pub struct StoreStatusOpen {
    /// Stable state observed under a shared lease. `None` means an exclusive
    /// holder prevented a stable observation before the bounded deadline.
    pub status: Option<ExtractionStatus>,
    /// `true` only when shared acquisition timed out behind a writer.
    pub rebuilding: bool,
    store: Option<Store>,
}

impl StoreStatusOpen {
    /// The retained read-only Store used to corroborate a Current state.
    #[must_use]
    pub fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    /// Consume this probe and return its retained read-only Store, if Current.
    #[must_use]
    pub fn into_store(self) -> Option<Store> {
        self.store
    }
}

/// Why a database's schema version could not be read (OD-19).
#[derive(Debug, thiserror::Error)]
pub enum SchemaVersionReadError {
    /// A file of the database (the main file or its write-ahead log) could
    /// not be read.
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The database could not be queried.
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("failed to create database directory {path}: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to open SQLite database {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("failed to configure SQLite pragmas for {path}: {source}")]
    Configure {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("failed to initialize or migrate SQLite schema for {path}: {source}")]
    Migrate {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    /// The database records a schema this binary does not know: a newer
    /// codegraph wrote it (OD-19). Nothing was changed. `discard_with_uninit`
    /// is whether `uninit --force` accepts the namespace's state, so the
    /// message offers it only where it works.
    #[error(
        "index database {path} was written by a newer CodeGraph (schema {found}; this binary supports schema {supported}); upgrade CodeGraph before using it{}",
        future_schema_discard_hint(*.discard_with_uninit)
    )]
    FutureSchema {
        path: PathBuf,
        found: i64,
        supported: i64,
        discard_with_uninit: bool,
    },
    /// The database's schema version could not be read, so it is not used or
    /// replaced. Nothing was changed.
    #[error(
        "failed to read the schema version of {path}: {source}; nothing was changed (run `codegraph status` to inspect the index)"
    )]
    ReadSchemaVersion {
        path: PathBuf,
        #[source]
        source: SchemaVersionReadError,
    },
    #[error(transparent)]
    Lease(#[from] IndexLeaseError),
    #[error(transparent)]
    LeaseValidation(#[from] IndexLeaseValidationError),
    #[error(
        "state-gated Store open rejected index state {status}{}",
        state_rejected_recovery(status)
    )]
    StateRejected { status: ExtractionStatus },
    #[error("{purpose} is not authorized for index state {status}")]
    WritePurposeRejected {
        purpose: StoreWritePurpose,
        status: ExtractionStatus,
    },
    #[error(
        "state is missing but a database artifact already exists at {path}; run `codegraph init` for the project to replace it"
    )]
    MissingStateWithDatabase { path: PathBuf },
    #[error("index state {status} exists without its permanent lock at {path}")]
    StateWithoutPermanentLock {
        status: ExtractionStatus,
        path: PathBuf,
    },
    #[error(
        "Current index state is blocked by the uninitialized tombstone at {path}; run `codegraph init` to rebuild the index"
    )]
    CurrentTombstoned { path: PathBuf },
    #[error("Current index state has no SQLite database at {path}")]
    CurrentDatabaseMissing { path: PathBuf },
    #[error("Current index state has an unexpected SQLite sidecar at {path}")]
    CurrentWithDatabaseSidecar { path: PathBuf },
    #[error("failed to inspect database artifact {path}: {source}")]
    InspectArtifact {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to read the journal mode of SQLite database {path}: {source}")]
    ReadJournalMode {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("failed to read extraction stamp from SQLite database {path}: {source}")]
    ReadExtractionStamp {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("SQLite database {path} has an invalid extraction stamp: {issue}")]
    InvalidExtractionStamp {
        path: PathBuf,
        issue: ExtractionStampIssue,
    },
    #[error("failed to read the namespace binding from SQLite database {path}: {source}")]
    ReadNamespaceBinding {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("failed to draw a namespace binding from the operating system: {source}")]
    GenerateNamespaceBinding {
        #[source]
        source: getrandom::Error,
    },
    #[error("failed to record the namespace binding in SQLite database {path}: {source}")]
    StampNamespaceBinding {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    /// Publishing the binding of an unbound `Current` namespace failed. The
    /// namespace is still `Current`, bound or not, and no row was changed.
    #[error(transparent)]
    PublishNamespaceBinding(#[from] StatePublishError),
    #[error("only a state-gated write Store may stamp the extraction version")]
    StampNotAuthorized,
    #[error("only a state-gated write Store may be closed as a rebuild finalizer")]
    CloseNotAuthorized,
    #[error(
        "only an incremental sync's writer of a current index may hand its lease back for a rebuild"
    )]
    HandBackNotAuthorized,
    #[error("failed to close the final SQLite connection for {path}: {source}")]
    Close {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("failed to checkpoint the SQLite write-ahead log for {path}: {source}")]
    CheckpointWal {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    /// A stale-sidecar recovery's connection could not prove itself the only
    /// one with the database open, so it folded nothing and closed: nothing
    /// was changed.
    #[error(
        "another connection may have SQLite database {path} open ({reason}); its write-ahead log was left as it is"
    )]
    DatabaseInUse { path: PathBuf, reason: String },
    #[error("failed to stamp extraction version in SQLite database {path}: {source}")]
    StampExtractionVersion {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// The recovery a [`StoreError::StateRejected`] message names besides its
/// state. `codegraph sync` migrates an index an older extraction version
/// built, and rebuilds a replaced database the same way.
fn state_rejected_recovery(status: &ExtractionStatus) -> &'static str {
    match status {
        ExtractionStatus::Outdated { .. } => {
            "; run `codegraph sync` to rebuild the index with the running CodeGraph version"
        }
        ExtractionStatus::Replaced { .. } => {
            "; run `codegraph sync` to rebuild the index from the project's files"
        }
        _ => "",
    }
}

/// The message of `refusal`, the read gate's refusal of the index at `paths`,
/// when the recovery its own message names does not work there; `None` when
/// it does.
///
/// `sync` refuses an index that still carries the uninit tombstone, and only
/// an explicit `init` rebuilds under it, so an outdated or a replaced index
/// beside the tombstone names `codegraph init` where
/// [`state_rejected_recovery`] names `codegraph sync`. The tombstone is looked
/// for with `symlink_metadata` at `paths.tombstone()`, the fixed file the read
/// gate looks for beside a current index, and nothing else is probed; when its
/// presence cannot be told, `init` is named, since it recovers either way.
#[must_use]
pub fn refusal_beside_the_uninit_tombstone(
    paths: &IndexPaths,
    refusal: &StoreError,
) -> Option<String> {
    let StoreError::StateRejected {
        status: status @ (ExtractionStatus::Outdated { .. } | ExtractionStatus::Replaced { .. }),
    } = refusal
    else {
        return None;
    };
    if matches!(artifact_exists(&paths.tombstone()), Ok(false)) {
        return None;
    }
    Some(format!(
        "state-gated Store open rejected index state {status} and still carries an uninit \
         tombstone; run `codegraph init` to rebuild it"
    ))
}

#[derive(Debug)]
pub struct Store {
    // Field order is protocol behavior: Rust drops fields in declaration order,
    // so the SQLite connection closes before the final retained lease owner
    // can unlock.
    pub(crate) conn: Connection,
    path: PathBuf,
    access: StoreAccess,
    guarded_paths: Option<IndexPaths>,
    lease: Option<IndexLease>,
    /// The node scans a read-only open keeps the answers of; the other
    /// accesses leave it empty.
    pub(crate) node_scans: NodeScans,
    /// The purpose [`Self::open_for_write`] opened this writer of a
    /// `Current` namespace for; `None` for every other Store.
    write_purpose: Option<StoreWritePurpose>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreAccess {
    Legacy,
    StateRead,
    StateWrite,
}

impl Store {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| StoreError::CreateDir {
                path: parent.to_path_buf(),
                source,
            })?;
        }

        refuse_non_regular_database(db_path)?;
        let mut conn = Connection::open(db_path).map_err(|source| StoreError::Open {
            path: db_path.to_path_buf(),
            source,
        })?;

        migrations::configure_auto_vacuum_for_fresh_db(&conn).map_err(|source| {
            StoreError::Configure {
                path: db_path.to_path_buf(),
                source,
            }
        })?;

        configure_connection(&conn).map_err(|source| StoreError::Configure {
            path: db_path.to_path_buf(),
            source,
        })?;

        migrations::ensure_schema_and_migrations(&mut conn)
            .map_err(|error| migration_error(db_path, error, false))?;

        Ok(Self {
            conn,
            path: db_path.to_path_buf(),
            access: StoreAccess::Legacy,
            guarded_paths: None,
            lease: None,
            node_scans: NodeScans::default(),
            write_purpose: None,
        })
    }

    /// Classify only the two fixed state slots. This never opens SQLite and
    /// never creates or mutates a filesystem entry, so it never reports
    /// [`ExtractionStatus::Replaced`]: only an open that reads the database can.
    #[must_use]
    pub fn extraction_status(paths: &IndexPaths) -> ExtractionStatus {
        classify(paths).status().clone()
    }

    /// Acquire and retain a bounded shared lease, require Current state, and
    /// corroborate the existing database through a read-only/no-create SQLite
    /// handle, the binding the state slot names, and the exact current
    /// extraction stamp. A database that is not the one the slot published is
    /// refused as [`ExtractionStatus::Replaced`].
    pub fn open_for_read(
        paths: &IndexPaths,
        deadline: Instant,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Self> {
        let lease = match IndexLease::acquire_shared_existing(paths, deadline, cancelled) {
            Ok(lease) => lease,
            Err(IndexLeaseError::LockNotFound { .. }) => {
                return Err(lockless_state_error(paths)?);
            }
            Err(error) => return Err(StoreError::Lease(error)),
        };
        let classification = classify(paths);
        let status = classification.status().clone();
        reject_missing_database_artifacts(paths, &status)?;
        if status != ExtractionStatus::Current {
            return Err(StoreError::StateRejected { status });
        }
        open_current_read_only(paths, lease, published_binding(&classification))?.map_err(
            |reason| StoreError::StateRejected {
                status: ExtractionStatus::Replaced { reason },
            },
        )
    }

    /// Probe status under a short shared lease. Contention is status data rather
    /// than an error and never opens SQLite. Non-Current states are reported
    /// without SQLite; Current is corroborated through [`Self::open_for_read`]'s
    /// exact read-only path while retaining the same acquired lease, and a
    /// database that is not the one the slot published is reported as
    /// [`ExtractionStatus::Replaced`] without a store.
    pub fn open_for_status(
        paths: &IndexPaths,
        deadline: Instant,
        cancelled: impl FnMut() -> bool,
    ) -> Result<StoreStatusOpen> {
        let lease = match IndexLease::acquire_shared_existing(paths, deadline, cancelled) {
            Ok(lease) => lease,
            Err(IndexLeaseError::TimedOut { .. }) => {
                return Ok(StoreStatusOpen {
                    status: None,
                    rebuilding: true,
                    store: None,
                });
            }
            Err(IndexLeaseError::LockNotFound { .. }) => {
                let status = Self::extraction_status(paths);
                if status == ExtractionStatus::Missing {
                    reject_missing_database_artifacts(paths, &status)?;
                    return Ok(StoreStatusOpen {
                        status: Some(status),
                        rebuilding: false,
                        store: None,
                    });
                }
                if matches!(
                    status,
                    ExtractionStatus::Future { .. } | ExtractionStatus::Corrupt { .. }
                ) {
                    return Err(StoreError::StateRejected { status });
                }
                return Err(StoreError::StateWithoutPermanentLock {
                    status,
                    path: paths.permanent_lock(),
                });
            }
            Err(error) => return Err(StoreError::Lease(error)),
        };

        let classification = classify(paths);
        let mut status = classification.status().clone();
        reject_missing_database_artifacts(paths, &status)?;
        let store = if status == ExtractionStatus::Current {
            match open_current_read_only(paths, lease, published_binding(&classification))? {
                Ok(store) => Some(store),
                Err(reason) => {
                    status = ExtractionStatus::Replaced { reason };
                    None
                }
            }
        } else {
            drop(lease);
            None
        };
        Ok(StoreStatusOpen {
            status: Some(status),
            rebuilding: false,
            store,
        })
    }

    /// Validate one already-held exclusive lease immediately, classify under
    /// it, and either open a corroborated Current DB or return an opaque,
    /// lease-retaining authorization for a later lifecycle operation.
    pub fn open_for_write(
        paths: &IndexPaths,
        lease: IndexLease,
        purpose: StoreWritePurpose,
    ) -> Result<StoreWriteOpen> {
        Self::open_for_write_with(paths, lease, purpose, || {})
    }

    /// Authorize the destructive rebuild used only by an explicit `init` retry.
    /// Unlike an ordinary reindex, this narrow recovery surface may accept a
    /// fully corroborated `Current` database whose tombstone remains after the
    /// prior finalizer published Current but failed to remove that tombstone.
    /// The namespace is still not readable until the explicit retry completes.
    /// A copied project's all-`OwnerMismatch` slots are normalized to `Missing`
    /// by `crate::rebuild` under the same lease before this gate; this function
    /// itself never accepts a `Corrupt` classification.
    pub(crate) fn open_for_explicit_init_rebuild(
        paths: &IndexPaths,
        lease: IndexLease,
    ) -> Result<StoreWriteOpen> {
        Self::open_for_write_with_options(
            paths,
            lease,
            StoreWritePurpose::FullRebuild,
            true,
            true,
            false,
            LockWait::Ordinary,
            || {},
        )
    }

    /// Authorize the rebuild an automatic initialization runs, which builds
    /// only a namespace still `Missing` under `lease`. The gate is a reindex's,
    /// except that a `Current` namespace is corroborated the way an incremental
    /// sync corroborates one: a live reader's `-wal`/`-shm` beside the
    /// checkpointed database do not refuse it. `crate::rebuild` reports such a
    /// namespace already current and changes nothing, so this never authorizes
    /// replacing a database a reader has open.
    pub(crate) fn open_for_auto_init_rebuild(
        paths: &IndexPaths,
        lease: IndexLease,
    ) -> Result<StoreWriteOpen> {
        Self::open_for_write_with_options(
            paths,
            lease,
            StoreWritePurpose::FullRebuild,
            false,
            false,
            true,
            LockWait::Ordinary,
            || {},
        )
    }

    fn open_for_write_with(
        paths: &IndexPaths,
        lease: IndexLease,
        purpose: StoreWritePurpose,
        before_write_open: impl FnOnce(),
    ) -> Result<StoreWriteOpen> {
        Self::open_for_write_with_options(
            paths,
            lease,
            purpose,
            false,
            false,
            false,
            LockWait::Ordinary,
            before_write_open,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_for_write_with_options(
        paths: &IndexPaths,
        lease: IndexLease,
        purpose: StoreWritePurpose,
        allow_current_tombstone: bool,
        allow_missing_database_artifacts: bool,
        allow_current_live_sidecar: bool,
        lock_wait: LockWait,
        before_write_open: impl FnOnce(),
    ) -> Result<StoreWriteOpen> {
        lease.validate_exclusive(paths)?;
        let classification = classify(paths);
        let status = classification.status().clone();
        let published = published_binding(&classification).map(str::to_owned);

        // Every Corrupt classification that reaches this gate is refused. The
        // explicit-init OwnerMismatch-only normalization, when applicable, has
        // already removed every mismatched present slot under this same lease,
        // so it reaches this gate as Missing rather than weakening this rule.
        if matches!(
            status,
            ExtractionStatus::Future { .. } | ExtractionStatus::Corrupt { .. }
        ) {
            return Err(StoreError::StateRejected { status });
        }
        if status == ExtractionStatus::Missing
            && !allow_missing_database_artifacts
            && let Some(path) = first_existing_database_artifact(paths)?
        {
            return Err(StoreError::MissingStateWithDatabase { path });
        }

        match purpose {
            StoreWritePurpose::CurrentMutation
            | StoreWritePurpose::IncrementalSync
            | StoreWritePurpose::StaleSidecarRecovery
                if status == ExtractionStatus::Current =>
            {
                // Corroborate through a separate read-only/no-create handle before
                // any write-capable setup can alter pragmas or sidecars. An
                // incremental sync tolerates a live reader's sidecars (see
                // `corroborate_current_database_options`); the stamp still comes
                // from the checkpointed main-file bytes. Stale-sidecar recovery
                // exists precisely BECAUSE sidecars are present, so it tolerates
                // them for the same reason — and, once its connection proves no
                // other one has the database open, folds them away.
                let corroborated = corroborate_current_database_options(
                    paths,
                    published.as_deref(),
                    true,
                    false,
                    matches!(
                        purpose,
                        StoreWritePurpose::IncrementalSync
                            | StoreWritePurpose::StaleSidecarRecovery
                    ),
                )?;
                if let CurrentDatabase::Replaced(reason) = corroborated {
                    // Not the database this namespace published: no row of it
                    // is updated. An incremental sync rebuilds it from source,
                    // as it migrates an Outdated namespace, under the same lease.
                    let status = ExtractionStatus::Replaced { reason };
                    return if purpose == StoreWritePurpose::IncrementalSync {
                        Ok(StoreWriteOpen::FullRebuildRequired(
                            StoreWriteAuthorization {
                                status,
                                purpose,
                                lease,
                            },
                        ))
                    } else {
                        Err(StoreError::WritePurposeRejected { purpose, status })
                    };
                }
                drop(corroborated);
                refuse_non_regular_database(&paths.current_db())?;
                before_write_open();
                // The fixed lock path may be replaced after classification and
                // read-only corroboration. Revalidate the exact held handle at
                // the latest checkpoint, immediately before the first
                // write-capable SQLite open.
                lease.validate_exclusive(paths)?;
                let db_path = paths.current_db();
                let mut conn =
                    Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                        .map_err(|source| StoreError::Open {
                            path: db_path.clone(),
                            source,
                        })?;
                let configured = match lock_wait {
                    LockWait::Ordinary => configure_connection(&conn),
                    LockWait::Until(deadline) => configure_connection_waiting(
                        &conn,
                        deadline.saturating_duration_since(Instant::now()),
                    ),
                };
                configured.map_err(|source| match lock_wait {
                    // The lock another connection holds outlasted the wait:
                    // that connection has the database open. Nothing was
                    // written, and this connection closes as it returns.
                    LockWait::Until(_)
                        if purpose == StoreWritePurpose::StaleSidecarRecovery
                            && is_lock_contention(&source) =>
                    {
                        StoreError::DatabaseInUse {
                            path: db_path.clone(),
                            reason: source.to_string(),
                        }
                    }
                    _ => StoreError::Configure {
                        path: db_path.clone(),
                        source,
                    },
                })?;
                // Before anything is written: a recovery folds a log only on a
                // connection proven the only one with the database open. While
                // another may have it open, this connection closes (leaving
                // the log and the shared memory to that one) and nothing has
                // changed.
                if purpose == StoreWritePurpose::StaleSidecarRecovery
                    && let Err(reason) = prove_sole_connection(&conn)
                {
                    drop(conn);
                    return Err(StoreError::DatabaseInUse {
                        path: db_path,
                        reason,
                    });
                }
                // A Current index this binary did not build may be a schema
                // behind (an extraction-version-22 index is schema 9 or later,
                // so this is v10's DDL at most): migrate it under the same
                // exclusive lease before the first write (W5-09e).
                migrations::ensure_schema_and_migrations(&mut conn)
                    .map_err(|error| migration_error(&db_path, error, true))?;
                let store = Self {
                    conn,
                    path: db_path,
                    access: StoreAccess::StateWrite,
                    guarded_paths: Some(paths.clone()),
                    lease: Some(lease),
                    node_scans: NodeScans::default(),
                    write_purpose: Some(purpose),
                };
                // A slot an older release published names no binding. The
                // first sync binds it, before its own first change, and a
                // sync after a crash that cut the binding short finishes it.
                if purpose == StoreWritePurpose::IncrementalSync {
                    if published.is_none() {
                        store.bind_unbound_current()?;
                    } else if crate::index_state_publisher::unbound_current_beside_bound(
                        &classification,
                    )
                    .is_some()
                    {
                        store.retire_unbound_current()?;
                    }
                }
                Ok(StoreWriteOpen::Current(Box::new(store)))
            }
            // Frozen plan lines 557-565: an incremental sync classifies BEFORE
            // row mutation. A namespace that is not a corroborated Current
            // cannot be updated file-by-file, so Missing / Outdated / a
            // recoverable Building escalate to a forced full migration through
            // the SAME retained exclusive lease. Future/Corrupt were already
            // refused above, and `Uninitialized` falls through to the catch-all
            // rejection because only an explicit `init` may rebuild it.
            StoreWritePurpose::IncrementalSync
                if matches!(
                    status,
                    ExtractionStatus::Missing
                        | ExtractionStatus::Outdated { .. }
                        | ExtractionStatus::Building { .. }
                ) =>
            {
                Ok(StoreWriteOpen::FullRebuildRequired(
                    StoreWriteAuthorization {
                        status,
                        purpose,
                        lease,
                    },
                ))
            }
            StoreWritePurpose::FullRebuild => {
                let status = if status == ExtractionStatus::Current {
                    corroborate_current_database_options(
                        paths,
                        published.as_deref(),
                        true,
                        allow_current_tombstone,
                        allow_current_live_sidecar,
                    )?
                    .into_status()
                } else {
                    status
                };
                Ok(StoreWriteOpen::FullRebuildRequired(
                    StoreWriteAuthorization {
                        status,
                        purpose,
                        lease,
                    },
                ))
            }
            StoreWritePurpose::UninitContinuation
                if matches!(
                    status,
                    ExtractionStatus::Current
                        | ExtractionStatus::Building { .. }
                        | ExtractionStatus::Uninitialized
                        | ExtractionStatus::Outdated { .. }
                ) =>
            {
                // A live reader may legitimately have recreated WAL/SHM on a
                // still-Current namespace. Uninit owns the exclusive lease,
                // corroborates the checkpointed main-file extraction stamp,
                // then publishes Uninitialized before deleting those
                // sidecars. Rejecting them here would make that required
                // cleanup path unreachable. A replaced database is discarded
                // the same way.
                let status = if status == ExtractionStatus::Current {
                    corroborate_current_for_uninit(paths, published.as_deref())?.into_status()
                } else {
                    status
                };
                Ok(StoreWriteOpen::UninitContinuation(
                    StoreWriteAuthorization {
                        status,
                        purpose,
                        lease,
                    },
                ))
            }
            _ => Err(StoreError::WritePurposeRejected { purpose, status }),
        }
    }

    /// Open the fresh, write-capable target of an in-progress destructive
    /// rebuild under a clone of the caller's already-validated exclusive lease.
    ///
    /// The caller (`crate::rebuild`) has already published `phase=building` and
    /// removed the previous database files, so this deliberately CREATES the
    /// database and runs schema setup. It is not a state-classifying entry point:
    /// classification happened once, before publication, in
    /// [`Self::open_for_write`].
    pub(crate) fn open_rebuild_target_with(
        paths: &IndexPaths,
        lease: &IndexLease,
        before_open: impl FnOnce(),
    ) -> Result<Self> {
        let db_path = paths.current_db();
        refuse_non_regular_database(&db_path)?;
        // `IndexLease::create_exclusive` created the root for an initial
        // namespace, while existing acquisition proved it already existed. Do
        // not insert filesystem work between this immediate capability check and
        // SQLite's write-capable open.
        before_open();
        lease.validate_exclusive(paths)?;
        let mut conn = Connection::open(&db_path).map_err(|source| StoreError::Open {
            path: db_path.clone(),
            source,
        })?;
        lease.validate_exclusive(paths)?;
        migrations::configure_auto_vacuum_for_fresh_db(&conn).map_err(|source| {
            StoreError::Configure {
                path: db_path.clone(),
                source,
            }
        })?;
        configure_connection_for_rebuild(&conn, paths, lease, &db_path)?;
        lease.validate_exclusive(paths)?;
        migrations::ensure_schema_and_migrations(&mut conn)
            .map_err(|error| migration_error(&db_path, error, false))?;
        Ok(Self {
            conn,
            path: db_path,
            access: StoreAccess::StateWrite,
            guarded_paths: Some(paths.clone()),
            lease: Some(lease.clone()),
            node_scans: NodeScans::default(),
            write_purpose: None,
        })
    }

    /// Fold a DEAD previous owner's leftover write-ahead log back into the main
    /// database file of an otherwise fully corroborated `Current` namespace,
    /// so SQLite removes the `-wal`/`-shm` sidecars and the sidecar-free
    /// artifact shape [`Self::open_for_read`] requires is restored.
    ///
    /// A daemon SIGKILLed with an open SQLite connection leaves un-checkpointed
    /// `-wal`/`-shm` behind. The read gate then refuses the namespace forever,
    /// which is correct as a READ contract but leaves recovery impossible
    /// without `codegraph init`. This is that recovery, and it never relaxes the
    /// read gate: the fold happens under the ONE outer exclusive lease, the
    /// `Current` contract (tombstone absence, database presence, exact
    /// main-file extraction stamp) is corroborated first, and the caller then
    /// re-enters the UNCHANGED strict read path.
    ///
    /// The lease excludes cooperating writers only, not a live daemon that is
    /// merely idle or any other connection, so the fold runs on a connection
    /// that first proves itself the only one with the database open (see
    /// `prove_sole_connection`) and keeps that proof until it closes. SQLite
    /// removes `-wal` and `-shm` itself in that close; nothing is removed by
    /// path. Safety rests on that lease and that proof alone. A caller that is
    /// not the project's live daemon should still rule out a live previous
    /// RENDEZVOUS owner first, which spares a live daemon the attempt. The
    /// live daemon itself recovers only its own project, through
    /// [`Self::recover_sidecars_for_refused_read`], when the read gate refused
    /// one of its reads for a sidecar, so it also folds the log that a
    /// connection which is no longer open, such as a read-only one that closed
    /// last, left behind.
    ///
    /// Reports `Ok(false)` — changing nothing — when there is nothing to
    /// recover (no sidecar before the exclusive acquisition, once it is held,
    /// or once a lost acquisition has ended), when the namespace is not a
    /// tombstone-free `Current`, when the bounded exclusive acquisition loses
    /// to a LIVE holder (a running daemon or a long-lived MCP reader
    /// legitimately owns those sidecars), or when another connection may have
    /// the database open.
    /// It also reports `Ok(false)`, the log folded, when a sidecar is still
    /// there after the close: one SQLite kept, or one a connection opened since.
    ///
    /// A leftover rollback `-journal` is deliberately NOT unlinked here: the
    /// write-capable open below is what lets SQLite itself replay and retire a
    /// hot journal, and unlinking one by hand would discard committed pages.
    pub fn recover_stale_current_sidecars(
        paths: &IndexPaths,
        deadline: Instant,
        cancelled: impl FnMut() -> bool,
    ) -> Result<bool> {
        Ok(Self::recover_stale_current_sidecars_with(
            paths,
            deadline,
            cancelled,
            LockWait::Ordinary,
            || {},
            || {},
        )? == SidecarRecovery::Folded)
    }

    /// The stale-sidecar recovery a running daemon makes for its own project
    /// when the read gate refused one of its reads for a `-wal`/`-shm`
    /// sidecar: [`Self::recover_stale_current_sidecars`], except that
    /// `deadline` also ends every wait for SQLite's locks, from before the
    /// recovering connection's first pragma that touches the database. A lock
    /// another connection, in any process, still holds then means that
    /// connection has the database open: this reports
    /// [`SidecarRecovery::Declined`], the connection closed and nothing
    /// changed, where the startup recovery reports a configuration failure
    /// after SQLite's ordinary five-second wait. It also tells
    /// [`SidecarRecovery::NoSidecar`], the sidecars gone without it, from the
    /// other cases the startup recovery reports as `Ok(false)`.
    pub fn recover_sidecars_for_refused_read(
        paths: &IndexPaths,
        deadline: Instant,
        cancelled: impl FnMut() -> bool,
    ) -> Result<SidecarRecovery> {
        Self::recover_stale_current_sidecars_with(
            paths,
            deadline,
            cancelled,
            LockWait::Until(deadline),
            || {},
            || {},
        )
    }

    /// [`Self::recover_sidecars_for_refused_read`], its connection waiting
    /// `lock_wait` for SQLite's locks, calling `before_write_open` just before
    /// the write-capable open and `after_close` once the recovering
    /// connection has closed, before the sidecars are looked at.
    fn recover_stale_current_sidecars_with(
        paths: &IndexPaths,
        deadline: Instant,
        cancelled: impl FnMut() -> bool,
        lock_wait: LockWait,
        before_write_open: impl FnOnce(),
        after_close: impl FnOnce(),
    ) -> Result<SidecarRecovery> {
        if Self::extraction_status(paths) != ExtractionStatus::Current {
            return Ok(SidecarRecovery::Declined);
        }
        if artifact_exists(&paths.tombstone())? {
            return Ok(SidecarRecovery::Declined);
        }
        if first_existing_database_sidecar(paths)?.is_none() {
            return Ok(SidecarRecovery::NoSidecar);
        }
        let lease = match IndexLease::acquire_exclusive_existing(paths, deadline, cancelled) {
            Ok(lease) => lease,
            // The holder may be a concurrent recovery that folded the
            // sidecars meanwhile: look again, never remove.
            Err(IndexLeaseError::TimedOut { .. }) => {
                return Ok(if first_existing_database_sidecar(paths)?.is_none() {
                    SidecarRecovery::NoSidecar
                } else {
                    SidecarRecovery::Declined
                });
            }
            Err(IndexLeaseError::Cancelled { .. }) => return Ok(SidecarRecovery::Declined),
            Err(error) => return Err(StoreError::Lease(error)),
        };
        // A holder before this one, such as a concurrent recovery, may have
        // folded them: then there is nothing to fold, and nothing is opened.
        if first_existing_database_sidecar(paths)?.is_none() {
            return Ok(SidecarRecovery::NoSidecar);
        }
        let store = match Self::open_for_write_with_options(
            paths,
            lease.clone(),
            StoreWritePurpose::StaleSidecarRecovery,
            false,
            false,
            false,
            lock_wait,
            before_write_open,
        ) {
            Ok(StoreWriteOpen::Current(store)) => store,
            // A replaced database is no Current one to recover. The gate that
            // follows refuses one that records another binding as replaced,
            // naming its recovery, and one without its binding or stamp for
            // the sidecar; a sync rebuilds either.
            Err(
                StoreError::DatabaseInUse { .. }
                | StoreError::WritePurposeRejected {
                    status: ExtractionStatus::Replaced { .. },
                    ..
                },
            ) => return Ok(SidecarRecovery::Declined),
            Err(error) => return Err(error),
            Ok(other) => {
                unreachable!("stale sidecar recovery returned unexpected Store open: {other:?}")
            }
        };
        store.finish_current_mutation()?;
        after_close();
        // A check after the close, never a removal: a sidecar still there is
        // one SQLite kept or one another connection opened since.
        let folded_away = first_existing_database_sidecar(paths)?.is_none();
        drop(lease);
        Ok(if folded_away {
            SidecarRecovery::Folded
        } else {
            SidecarRecovery::Declined
        })
    }

    /// Explicit fallible completion of ONE state-gated incremental mutation of a
    /// `Current` namespace: fold the write-ahead log back into the main database
    /// file, then close the final SQLite connection (which releases this Store's
    /// lease clone last). The namespace stays `Current` throughout — an
    /// incremental sync republishes no state — so this attempts to restore the
    /// checkpointed, sidecar-free artifact shape a new reader corroborates.
    ///
    /// The checkpoint is best-effort by SQLite's own contract: a concurrent
    /// reader can leave the log un-truncated, which is reported as busy rather
    /// than as an error. Any genuine failure propagates.
    pub fn finish_current_mutation(self) -> Result<()> {
        self.validate_state_write_authority()?;
        self.checkpoint_wal_truncate()?;
        self.close()
    }

    /// Fold the write-ahead log back into the main database file and truncate the
    /// `-wal` sidecar. Used by the rebuild finalizer to make the extraction stamp
    /// durable in the main file that `Current` corroboration reads in place.
    pub(crate) fn checkpoint_wal_truncate(&self) -> Result<()> {
        self.validate_state_write_authority()?;
        self.conn
            .pragma_update(None, "wal_checkpoint", "TRUNCATE")
            .map_err(|source| StoreError::CheckpointWal {
                path: self.path.clone(),
                source,
            })
    }

    /// Explicitly close the final SQLite connection of a state-gated writer,
    /// propagating any close failure instead of discarding it in `Drop`. The
    /// retained lease clone is released only after the connection is closed.
    ///
    /// Lease validation and SQLite close are necessarily separate API calls:
    /// neither portable `std` nor SQLite exposes an atomic check-and-close
    /// primitive. "Immediately before" therefore means that this method inserts
    /// no other operation between the last capability validation and
    /// [`Connection::close`]; it does not claim portable atomicity.
    pub(crate) fn close(self) -> Result<()> {
        if self.access != StoreAccess::StateWrite {
            return Err(StoreError::CloseNotAuthorized);
        }
        // Closing a WAL connection may checkpoint or remove sidecars. Treat it
        // as a finalization mutation boundary, not as an authority-free drop.
        self.validate_state_write_authority()?;
        let Self {
            conn,
            path,
            access: _,
            guarded_paths: _,
            lease,
            node_scans: _,
            write_purpose: _,
        } = self;
        conn.close().map_err(|(_conn, source)| StoreError::Close {
            path: path.clone(),
            source,
        })?;
        // Explicit ordering: the lease clone is dropped only once no SQLite
        // handle for this namespace remains open in this process.
        drop(lease);
        Ok(())
    }

    /// Close this incremental sync's writer and hand the exclusive lease it
    /// holds to a rebuild of its `Current` namespace, which
    /// [`crate::resume_full_rebuild`] accepts as it accepts the authorization
    /// an `Outdated` namespace's sync is given: the namespace is rebuilt from
    /// source under the same lease, which no other writer or reader takes in
    /// between.
    ///
    /// Only a writer [`Self::open_for_write`] opened for
    /// [`StoreWritePurpose::IncrementalSync`] is handed back; any other Store
    /// is refused with [`StoreError::HandBackNotAuthorized`] and closed as it
    /// drops. The connection closes without a checkpoint of its own: the
    /// rebuild removes the database it wrote, whatever the sync changed in
    /// it.
    pub fn into_rebuild_authorization(self) -> Result<StoreWriteAuthorization> {
        if self.write_purpose != Some(StoreWritePurpose::IncrementalSync) {
            return Err(StoreError::HandBackNotAuthorized);
        }
        self.validate_state_write_authority()?;
        let Self {
            conn,
            path,
            access: _,
            guarded_paths: _,
            lease,
            node_scans: _,
            write_purpose: _,
        } = self;
        let lease = lease.expect("a validated state-gated writer holds its lease");
        // No SQLite handle of the namespace stays open in this process once
        // the lease passes to the rebuild.
        conn.close().map_err(|(_conn, source)| StoreError::Close {
            path: path.clone(),
            source,
        })?;
        Ok(StoreWriteAuthorization {
            status: ExtractionStatus::Current,
            purpose: StoreWritePurpose::IncrementalSync,
            lease,
        })
    }

    /// Write the store-owned extraction metadata key and exact current decimal
    /// value. Read/status/legacy Stores are rejected before SQL execution.
    pub fn stamp_extraction_version(&self) -> Result<usize> {
        self.validate_state_write_authority()
            .map_err(|error| match error {
                StoreError::CloseNotAuthorized => StoreError::StampNotAuthorized,
                other => other,
            })?;
        self.set_project_metadata(
            EXTRACTION_VERSION_KEY,
            &CURRENT_EXTRACTION_VERSION.to_string(),
        )
        .map_err(|source| StoreError::StampExtractionVersion {
            path: self.path.clone(),
            source,
        })
    }

    /// Record `binding` as this database's namespace binding. Gated like
    /// [`Self::stamp_extraction_version`]; the rebuild finalizer writes it
    /// beside the stamp, before the checkpoint that carries both into the main
    /// file.
    pub(crate) fn stamp_namespace_binding(&self, binding: &str) -> Result<usize> {
        self.validate_state_write_authority()
            .map_err(|error| match error {
                StoreError::CloseNotAuthorized => StoreError::StampNotAuthorized,
                other => other,
            })?;
        self.set_project_metadata(NAMESPACE_BINDING_KEY, binding)
            .map_err(|source| StoreError::StampNamespaceBinding {
                path: self.path.clone(),
                source,
            })
    }

    /// Bind the `Current` namespace this writer opened, whose state slot names
    /// no binding (an older release published it): record a new binding, fold
    /// it into the main database file, publish `Current` naming it, then
    /// remove the unbound slot that publication succeeded
    /// ([`Self::retire_unbound_current`]), all under the exclusive lease this
    /// writer holds and before its first change. A new binding every time: one
    /// a crash left in the database unpublished is never reused. When a
    /// connection outside the lease keeps the checkpoint from folding the
    /// whole log, nothing is published; the slot stays unbound, served as
    /// before, and the next writable open binds it.
    fn bind_unbound_current(&self) -> Result<()> {
        let binding = database_binding::generate()
            .map_err(|source| StoreError::GenerateNamespaceBinding { source })?;
        self.stamp_namespace_binding(&binding)?;
        if !self.checkpoint_wal_fully()? {
            return Ok(());
        }
        self.validate_state_write_authority()?;
        let (Some(paths), Some(lease)) = (&self.guarded_paths, &self.lease) else {
            return Err(StoreError::CloseNotAuthorized);
        };
        crate::index_state_publisher::bind_current_index_state(paths, lease, &binding)?;
        self.retire_unbound_current()
    }

    /// Remove the unbound `Current` slot beside this writer's bound one, the
    /// slot a binding publication succeeded. Kept, it would serve any
    /// database once the bound slot is gone. [`Self::bind_unbound_current`]
    /// removes it right after its publication; a writable open after a crash
    /// between the two removes it before its first change.
    fn retire_unbound_current(&self) -> Result<()> {
        self.validate_state_write_authority()?;
        let (Some(paths), Some(lease)) = (&self.guarded_paths, &self.lease) else {
            return Err(StoreError::CloseNotAuthorized);
        };
        crate::index_state_publisher::retire_unbound_current(paths, lease)?;
        Ok(())
    }

    /// [`Self::checkpoint_wal_truncate`], reporting whether SQLite completed it:
    /// `false` when another connection kept part of the log out of the main
    /// file.
    fn checkpoint_wal_fully(&self) -> Result<bool> {
        self.validate_state_write_authority()?;
        let busy = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(|source| StoreError::CheckpointWal {
                path: self.path.clone(),
                source,
            })?;
        Ok(busy == 0)
    }

    pub(crate) fn validate_state_write_authority(&self) -> Result<()> {
        if self.access != StoreAccess::StateWrite || self.lease.is_none() {
            return Err(StoreError::CloseNotAuthorized);
        }
        let paths = self
            .guarded_paths
            .as_ref()
            .expect("state-gated write Store always retains its IndexPaths");
        self.lease
            .as_ref()
            .expect("state-gated write Store always retains its lease")
            .validate_exclusive(paths)?;
        Ok(())
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Whether nothing can change what this Store reads while it is open: a
    /// read-only open reads the published database file in place, immutable,
    /// and holds, until it drops, the shared lease a writer's exclusive lease
    /// waits for. A writer's or a legacy open's database changes under it.
    pub(crate) fn reads_a_snapshot(&self) -> bool {
        self.access == StoreAccess::StateRead
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The database's journal mode, as `status` and the viewer report it.
    ///
    /// A read-only Store reads the published file in place through an
    /// `immutable` connection, which never opens the log, so `PRAGMA
    /// journal_mode` answers `delete` there whatever the file records. For
    /// such a Store the main file's header answers instead: SQLite's two
    /// format bytes (18 and 19) are both 2 in a write-ahead-log database,
    /// reported as `wal`. Any other database, and any other Store, is
    /// reported as the connection's PRAGMA answers. Only a read-only Store
    /// reads the header: its connection holds no SQLite lock, while closing a
    /// second handle on a file a writer's connection has locked would drop
    /// that connection's POSIX locks.
    pub fn journal_mode(&self) -> Result<String> {
        if self.reads_a_snapshot() && database_header_marks_wal(&self.path)? {
            return Ok("wal".to_string());
        }
        self.conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .map_err(|source| StoreError::ReadJournalMode {
                path: self.path.clone(),
                source,
            })
    }

    /// Return the native `-wal` sidecar size without opening SQLite. A missing
    /// sidecar is zero; every other filesystem inspection error remains typed.
    pub fn wal_size_bytes_for_path(db_path: &Path) -> Result<u64> {
        let wal = database_sidecar_path(db_path, "-wal");
        Ok(artifact_len(&wal)?.unwrap_or(0))
    }

    pub fn schema_version(&self) -> rusqlite::Result<i64> {
        migrations::get_current_version(&self.conn)
    }
}

/// A read-only Store over a corroborated `Current` database, or why the
/// database is not the one the namespace published (the lease is released).
fn open_current_read_only(
    paths: &IndexPaths,
    lease: IndexLease,
    published: Option<&str>,
) -> Result<std::result::Result<Store, ReplacedReason>> {
    let conn = match corroborate_current_database(paths, published)? {
        CurrentDatabase::Corroborated(conn) => conn,
        CurrentDatabase::Replaced(reason) => return Ok(Err(reason)),
    };
    Ok(Ok(Store {
        conn,
        path: paths.current_db(),
        access: StoreAccess::StateRead,
        guarded_paths: Some(paths.clone()),
        lease: Some(lease),
        node_scans: NodeScans::default(),
        write_purpose: None,
    }))
}

/// The binding the authoritative slot of `classification` names, if any.
fn published_binding(classification: &IndexStateClassification) -> Option<&str> {
    classification
        .authoritative()
        .and_then(|slot| slot.record.database_binding.as_deref())
}

/// What corroborating a `Current` namespace found its database to be.
enum CurrentDatabase {
    /// The database the namespace published, and the read-only connection
    /// that corroborated it, which a read goes on querying.
    Corroborated(Connection),
    /// Not the database the namespace published.
    Replaced(ReplacedReason),
}

impl CurrentDatabase {
    /// The status this corroboration gives a `Current` namespace, closing any
    /// handle it opened.
    fn into_status(self) -> ExtractionStatus {
        match self {
            Self::Corroborated(..) => ExtractionStatus::Current,
            Self::Replaced(reason) => ExtractionStatus::Replaced { reason },
        }
    }
}

fn corroborate_current_database(
    paths: &IndexPaths,
    published: Option<&str>,
) -> Result<CurrentDatabase> {
    corroborate_current_database_with(paths, published, false)
}

fn corroborate_current_database_with(
    paths: &IndexPaths,
    published: Option<&str>,
    allow_tombstone: bool,
) -> Result<CurrentDatabase> {
    corroborate_current_database_options(paths, published, true, allow_tombstone, false)
}

/// Corroborate a `Current` namespace from its main-database bytes.
///
/// `published` is the binding the authoritative state slot names. When it
/// names one, the database must record the same one; a database that records
/// another or none, or one that lost its extraction stamp, is not the database
/// the namespace published and is reported as replaced, ahead of the stamp and
/// schema checks, since neither tells anything about a database the namespace
/// did not publish. A database that records another binding is reported so
/// ahead of the sidecar refusal too; see the comment at that check. A database
/// without the `project_metadata` table records neither row (see
/// [`project_metadata_value`]). Only a schema positively newer than this
/// binary's still changes the answer, as it does beside a tombstone: the
/// rebuild would refuse such a database (see [`replaced`]).
///
/// `allow_live_sidecar` relaxes ONLY the sidecar check, and only for a
/// write-capable open or for an automatic initialization's gate, which reports
/// a corroborated `Current` namespace already current and writes nothing. The
/// sidecar-free rule is an artifact contract for the PUBLICATION and READ
/// paths: the rebuild finalizer checkpoints the stamp into
/// the main file and closes its connection before publishing `Current`, and a
/// reader refuses a namespace whose sidecars reappeared without a state change.
/// A live in-process reader (the MCP engine holds one for the server's whole
/// life) legitimately recreates `-wal`/`-shm` on an untouched Current namespace,
/// so demanding sidecar-freedom from an incremental WRITER would make every
/// watcher sync inside `serve` fail. The stamp is still read from the
/// already-checkpointed main-file bytes, so the version gate is unchanged.
fn corroborate_current_database_options(
    paths: &IndexPaths,
    published: Option<&str>,
    check_schema: bool,
    allow_tombstone: bool,
    allow_live_sidecar: bool,
) -> Result<CurrentDatabase> {
    let db_path = paths.current_db();
    if !allow_tombstone && artifact_exists(&paths.tombstone())? {
        // A database a newer codegraph wrote is reported as that before the
        // tombstone, whose recovery (`init`) would refuse it (OD-19); uninit
        // discards both.
        if check_schema && let Some(found) = newer_schema(&db_path) {
            return Err(StoreError::FutureSchema {
                path: db_path,
                found,
                supported: migrations::CURRENT_SCHEMA_VERSION,
                discard_with_uninit: uninit_would_discard(paths, &ExtractionStatus::Current),
            });
        }
        return Err(StoreError::CurrentTombstoned {
            path: paths.tombstone(),
        });
    }
    if !artifact_exists(&db_path)? {
        return Err(StoreError::CurrentDatabaseMissing { path: db_path });
    }
    let sidecar = if allow_live_sidecar {
        None
    } else {
        first_existing_database_sidecar(paths)?
    };
    // The connection reads the main file only; it opens no sidecar.
    let opened = open_read_only_without_sidecars(&db_path).and_then(|conn| {
        let mismatch = binding_mismatch(&conn, &db_path, published)?;
        Ok((mismatch, conn))
    });
    if let Some(path) = sidecar {
        // Beside a sidecar only a database that records another binding than
        // the slot names is answered as replaced: a published database's
        // binding never changes, and a rebuild starts from a new file, so that
        // one is not the published database whatever sits beside it, and the
        // rebuild that recovers it removes the sidecars with it. A missing
        // binding or stamp proves nothing here: a checkpoint another
        // connection held back can leave the published database's last rows
        // in the log. Every other answer stays the sidecar refusal.
        return match opened {
            Ok((Some(ReplacedReason::BindingMismatch), ..)) => {
                replaced(&db_path, check_schema, ReplacedReason::BindingMismatch)
            }
            _ => Err(StoreError::CurrentWithDatabaseSidecar { path }),
        };
    }
    let (mismatch, conn) = opened?;
    if let Some(reason) = mismatch {
        return replaced(&db_path, check_schema, reason);
    }
    let stamp =
        project_metadata_value::<String>(&conn, EXTRACTION_VERSION_KEY).map_err(|source| {
            StoreError::ReadExtractionStamp {
                path: db_path.clone(),
                source,
            }
        })?;
    if stamp.is_none() {
        // Every database a rebuild publishes carries its stamp.
        return replaced(&db_path, check_schema, ReplacedReason::StampMissing);
    }
    validate_extraction_stamp(&db_path, stamp)?;
    if check_schema {
        if allow_live_sidecar && !log_is_absent_or_empty(&db_path)? {
            // A writer's log may hold a newer schema the main file lacks. Read
            // it as its next opener would, before any writable open touches
            // the database (OD-19). That read refuses a log that is not a
            // regular file.
            check_schema_version_with_log(&db_path)?;
        } else {
            // No log, or an empty regular file, so the main file is the whole
            // database.
            check_schema_version(&db_path, &conn)?;
        }
    }
    Ok(CurrentDatabase::Corroborated(conn))
}

/// Why the database does not record `published`, the binding its `Current`
/// state slot names; `None` when it does or when the slot names none. Only
/// two well-formed, equal bindings match.
fn binding_mismatch(
    conn: &Connection,
    db_path: &Path,
    published: Option<&str>,
) -> Result<Option<ReplacedReason>> {
    let Some(published) = published else {
        return Ok(None);
    };
    let recorded = project_metadata_value::<rusqlite::types::Value>(conn, NAMESPACE_BINDING_KEY)
        .map_err(|source| StoreError::ReadNamespaceBinding {
            path: db_path.to_path_buf(),
            source,
        })?;
    Ok(match recorded {
        None => Some(ReplacedReason::BindingMissing),
        Some(rusqlite::types::Value::Text(recorded))
            if recorded == published && database_binding::is_well_formed(published) =>
        {
            None
        }
        Some(_) => Some(ReplacedReason::BindingMismatch),
    })
}

/// The database at `db_path` that the namespace did not publish, for
/// `reason`, unless `check_schema` and it records a schema newer than this
/// binary's. The rebuild that replaces a replaced database refuses one a newer
/// codegraph wrote (OD-19), so `codegraph sync` would not recover it: it is
/// refused as the newer codegraph's, as it is beside a tombstone, naming the
/// recovery that works. `uninit --force` discards it, since uninit's own
/// corroboration reads the same bytes without a schema check and finds the
/// database replaced.
fn replaced(db_path: &Path, check_schema: bool, reason: ReplacedReason) -> Result<CurrentDatabase> {
    if check_schema && let Some(found) = newer_schema(db_path) {
        return Err(StoreError::FutureSchema {
            path: db_path.to_path_buf(),
            found,
            supported: migrations::CURRENT_SCHEMA_VERSION,
            discard_with_uninit: true,
        });
    }
    Ok(CurrentDatabase::Replaced(reason))
}

/// The schema the database at `db_path` records when it is positively newer
/// than this binary's, read as its next opener would read it, its committed
/// write-ahead log included, without touching a file (OD-19). A version that
/// cannot be read gives `None` here: only a positively newer one changes an
/// answer.
fn newer_schema(db_path: &Path) -> Option<i64> {
    match crate::schema_probe::probe_schema_version(db_path) {
        Ok(crate::schema_probe::ProbedSchema::Version(found))
            if found > migrations::CURRENT_SCHEMA_VERSION =>
        {
            Some(found)
        }
        _ => None,
    }
}

/// `key`'s value in the `project_metadata` table of the database `conn`
/// reads. Every database a rebuild publishes has that table; one without it,
/// such as another tool's database, records no row, so the table's absence
/// reads as the row's. Any other failure, the table's shape or a damaged page
/// included, is returned.
fn project_metadata_value<T: rusqlite::types::FromSql>(
    conn: &Connection,
    key: &str,
) -> rusqlite::Result<Option<T>> {
    let has_table = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'project_metadata'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !has_table {
        return Ok(None);
    }
    conn.query_row(
        "SELECT value FROM project_metadata WHERE key = ?1",
        [key],
        |row| row.get::<_, T>(0),
    )
    .optional()
}

/// The corroboration `uninit --force` runs on a `Current` namespace before its
/// first change. OD-19: no schema check, so uninit stays the way to discard a
/// newer codegraph's index; it still reads the extraction stamp row. A
/// tombstone beside `Current` is an init that published but could not remove
/// it: uninit discards that index too, and the tombstone stays.
fn corroborate_current_for_uninit(
    paths: &IndexPaths,
    published: Option<&str>,
) -> Result<CurrentDatabase> {
    corroborate_current_database_options(paths, published, false, true, true)
}

/// Whether `uninit --force` would discard the namespace in `status` now: a
/// state it accepts, and for `Current` its own read-only corroboration
/// (database present, main file readable, extraction stamp this binary's, or
/// a replaced database, which uninit discards too). A refusal offers uninit
/// only when this holds; it creates and writes no file.
pub(crate) fn uninit_would_discard(paths: &IndexPaths, status: &ExtractionStatus) -> bool {
    crate::uninit::uninit_accepts(status)
        && (*status != ExtractionStatus::Current
            || corroborate_current_for_uninit(paths, published_binding(&classify(paths))).is_ok())
}

/// Refuse a database that records a schema newer than this binary's, read on
/// the connection that will be used (OD-19). An unreadable version fails
/// closed.
/// The recovery a [`StoreError::FutureSchema`] message offers besides
/// upgrading.
fn future_schema_discard_hint(discard_with_uninit: bool) -> &'static str {
    if discard_with_uninit {
        ", or discard it with `codegraph uninit --force` and rebuild it with `codegraph init`"
    } else {
        ""
    }
}

fn check_schema_version(db_path: &Path, conn: &Connection) -> Result<()> {
    let found =
        migrations::get_current_version(conn).map_err(|source| StoreError::ReadSchemaVersion {
            path: db_path.to_path_buf(),
            source: source.into(),
        })?;
    if found > migrations::CURRENT_SCHEMA_VERSION {
        return Err(StoreError::FutureSchema {
            path: db_path.to_path_buf(),
            found,
            supported: migrations::CURRENT_SCHEMA_VERSION,
            discard_with_uninit: true,
        });
    }
    Ok(())
}

/// [`check_schema_version`] for a database whose write-ahead log may hold
/// committed frames: the main file plus those frames, read into memory without
/// creating or writing any file.
fn check_schema_version_with_log(db_path: &Path) -> Result<()> {
    match crate::schema_probe::probe_schema_version(db_path) {
        Ok(crate::schema_probe::ProbedSchema::Version(found))
            if found > migrations::CURRENT_SCHEMA_VERSION =>
        {
            Err(StoreError::FutureSchema {
                path: db_path.to_path_buf(),
                found,
                supported: migrations::CURRENT_SCHEMA_VERSION,
                discard_with_uninit: true,
            })
        }
        Ok(crate::schema_probe::ProbedSchema::Version(_)) => Ok(()),
        Ok(crate::schema_probe::ProbedSchema::Absent) => Err(StoreError::CurrentDatabaseMissing {
            path: db_path.to_path_buf(),
        }),
        Ok(crate::schema_probe::ProbedSchema::NotSqlite) => Err(StoreError::ReadSchemaVersion {
            path: db_path.to_path_buf(),
            source: rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOTADB),
                None,
            )
            .into(),
        }),
        Err(source) => Err(StoreError::ReadSchemaVersion {
            path: db_path.to_path_buf(),
            source,
        }),
    }
}

/// `discard_with_uninit` as [`StoreError::FutureSchema`] documents it: true
/// where the caller opened a `Current` namespace.
fn migration_error(
    db_path: &Path,
    error: migrations::MigrationError,
    discard_with_uninit: bool,
) -> StoreError {
    match error {
        migrations::MigrationError::Sqlite(source) => StoreError::Migrate {
            path: db_path.to_path_buf(),
            source,
        },
        migrations::MigrationError::NewerSchema { found, supported } => StoreError::FutureSchema {
            path: db_path.to_path_buf(),
            found,
            supported,
            discard_with_uninit,
        },
    }
}

/// Open the database at `db_path` to read it where it is, in SQLite's
/// read-only mode through an `immutable` `file:` URI ([`immutable_read_uri`]).
///
/// SQLite then reads the main file's pages as queries need them. It takes no
/// lock, looks for no change another connection made, and never opens or
/// creates `-wal` or `-shm`, so a read sees what the last checkpoint left in
/// the main file and leaves every file as it was. The callers make that the
/// whole database: the read gate refuses a database beside a sidecar, and a
/// sync's corroboration reads a non-empty log separately. Nothing changes the
/// file while a read-only Store reads it: the Store holds the namespace's
/// shared lease, which a cooperating writer's exclusive lease waits for. The
/// connection keeps the file open for the Store's whole life, so on Unix a
/// rename that replaces the database leaves this read on the file it opened.
/// On Windows replacing or deleting the database while the Store is open
/// fails instead: SQLite opens the file without `FILE_SHARE_DELETE`, as it
/// did for the connection that held the file open while the read copied it
/// into memory.
///
/// An open that fails names `db_path` where SQLite's message names the URI,
/// so its error reads as SQLite's open of the path itself reads.
fn open_read_only_without_sidecars(db_path: &Path) -> Result<Connection> {
    refuse_non_regular_database(db_path)?;
    let open_error = |source| StoreError::Open {
        path: db_path.to_path_buf(),
        source,
    };
    let uri = immutable_read_uri(db_path).map_err(open_error)?;
    Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|source| open_error(naming_the_path(source, &uri, db_path)))
}

/// The query of every URI [`immutable_read_uri`] builds.
const IMMUTABLE_READ: &str = "?mode=ro&immutable=1";

/// `db_path` as a read-only, `immutable` `file:` URI that SQLite decodes back
/// to the same bytes. Every byte outside `A-Z a-z 0-9 - . _ ~` is written as
/// `%HH`: `/`, `\`, `:`, `%`, `?`, `#`, `&`, `=`, `+`, `;`, a space, non-ASCII
/// and bytes that are not UTF-8 alike. So nothing in the path starts an
/// authority, a query or a fragment, and `file:` is never followed by `//`.
///
/// The bytes are a Unix path's own and a Windows path's UTF-8. A Windows path
/// that is not Unicode is refused (`InvalidPath`), and so is a path holding a
/// NUL byte (`NulError`), as `rusqlite` refuses both when it is handed the
/// path itself; SQLite would read `%00` as the end of the path.
fn immutable_read_uri(db_path: &Path) -> rusqlite::Result<String> {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt as _;
        db_path.as_os_str().as_bytes()
    };
    #[cfg(not(unix))]
    let bytes = db_path
        .to_str()
        .ok_or_else(|| rusqlite::Error::InvalidPath(db_path.to_path_buf()))?
        .as_bytes();
    if let Err(nul) = std::ffi::CString::new(bytes) {
        return Err(rusqlite::Error::NulError(nul));
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut uri = String::with_capacity("file:".len() + bytes.len() * 3 + IMMUTABLE_READ.len());
    uri.push_str("file:");
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            uri.push(char::from(byte));
        } else {
            uri.push('%');
            uri.push(char::from(HEX[usize::from(byte >> 4)]));
            uri.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    uri.push_str(IMMUTABLE_READ);
    Ok(uri)
}

/// `source`, SQLite's failure to open `uri`, with `db_path` where its message
/// names `uri`: `rusqlite` appends the name it opened to the message of a
/// failed open, and the error names the database by its path.
fn naming_the_path(source: rusqlite::Error, uri: &str, db_path: &Path) -> rusqlite::Error {
    match source {
        rusqlite::Error::SqliteFailure(failure, Some(message)) if message.contains(uri) => {
            let message = message.replace(uri, &db_path.display().to_string());
            rusqlite::Error::SqliteFailure(failure, Some(message))
        }
        other => other,
    }
}

/// A `sqlite3_malloc64` buffer holding a database image, freed on drop until
/// [`Self::into_raw`] hands it to SQLite.
pub(crate) struct SqliteImage {
    allocation: std::ptr::NonNull<u8>,
    len: usize,
}

impl SqliteImage {
    /// A SQLite-owned copy of `bytes`, for an image assembled in memory.
    pub(crate) fn copy_from(bytes: &[u8]) -> std::io::Result<Self> {
        read_image_of_len(&mut &bytes[..], bytes.len())
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: `allocation` is a live `len`-byte allocation this value owns.
        unsafe { std::slice::from_raw_parts(self.allocation.as_ptr(), self.len) }
    }

    fn into_raw(self) -> *mut u8 {
        // SQLite takes the buffer over: this value must not free it.
        std::mem::ManuallyDrop::new(self).allocation.as_ptr()
    }
}

impl Drop for SqliteImage {
    fn drop(&mut self) {
        // SAFETY: the buffer came from sqlite3_malloc64 and was never handed to
        // SQLite (`into_raw` never drops the value).
        unsafe { rusqlite::ffi::sqlite3_free(self.allocation.as_ptr().cast()) };
    }
}

/// Refuse a database path that names a FIFO, device or socket, links
/// followed, before SQLite opens it: SQLite would wait for a FIFO's writer in
/// its read-only open. A missing path or a directory is left to SQLite, which
/// creates the one and refuses the other itself. Only a `stat`: opening and
/// closing the file here would drop the POSIX locks SQLite holds on it in this
/// process.
fn refuse_non_regular_database(db_path: &Path) -> Result<()> {
    match std::fs::metadata(db_path) {
        Ok(metadata) if !metadata.is_file() && !metadata.is_dir() => {
            Err(StoreError::InspectArtifact {
                path: db_path.to_path_buf(),
                source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"),
            })
        }
        _ => Ok(()),
    }
}

/// Whether the SQLite database at `db_path` is a write-ahead-log database by
/// its header: the file format write and read versions, bytes 18 and 19, are
/// both 2. The file is opened as a regular file, links followed.
fn database_header_marks_wal(db_path: &Path) -> Result<bool> {
    use std::io::Read as _;
    let mut header = [0_u8; 20];
    codegraph_core::source_file::open_regular_file(db_path)
        .and_then(|(mut file, _)| file.read_exact(&mut header))
        .map_err(|source| StoreError::InspectArtifact {
            path: db_path.to_path_buf(),
            source,
        })?;
    Ok(header.starts_with(b"SQLite format 3\0") && header[18] == 2 && header[19] == 2)
}

// Test builds only: the bytes of database images this thread has read into
// memory through `read_image_of_len`, so a test can tell an open that read a
// whole database from one that read none of it.
#[cfg(test)]
thread_local! {
    pub(crate) static IMAGE_BYTES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Read `len` bytes from `file` into a SQLite-owned buffer of that length, in
/// one copy. A source that holds more or fewer bytes fails the read, so no
/// torn image reaches SQLite.
fn read_image_of_len(file: &mut impl std::io::Read, len: usize) -> std::io::Result<SqliteImage> {
    #[cfg(test)]
    IMAGE_BYTES_READ.with(|read| read.set(read.get() + u64::try_from(len).unwrap_or(u64::MAX)));
    let size = u64::try_from(len.max(1)).map_err(|_| std::io::Error::other("database size"))?;
    // SAFETY: a plain allocation of `size` bytes, owned by the returned image
    // (or freed by its drop on every early return below).
    let allocation = unsafe { rusqlite::ffi::sqlite3_malloc64(size) };
    let allocation = std::ptr::NonNull::new(allocation.cast::<u8>())
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;
    let image = SqliteImage { allocation, len };
    // SAFETY: the allocation holds at least `len` writable bytes.
    let buffer = unsafe { std::slice::from_raw_parts_mut(image.allocation.as_ptr(), len) };
    file.read_exact(buffer)?;
    let mut past = [0u8; 1];
    if file.read(&mut past)? != 0 {
        return Err(std::io::Error::other("database changed while it was read"));
    }
    Ok(image)
}

pub(crate) fn deserialize_read_only(
    conn: &mut Connection,
    image: SqliteImage,
) -> rusqlite::Result<()> {
    if image.len == 0 {
        // An empty file fails as it did when its zero-byte copy could not be
        // allocated.
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOMEM),
            None,
        ));
    }
    let (_, deserialize_size) = deserialize_sizes(image.len)?;
    let bytes = image.bytes();
    let normalize = bytes.len() >= 20 && bytes.starts_with(b"SQLite format 3\0");
    let allocation = image.into_raw();
    if normalize {
        // A clean checkpointed WAL database still records WAL read/write format
        // bytes (2) in its main-file header. The deserialized image has no WAL
        // sidecar by design, so normalize only this private in-memory copy to
        // rollback format (1) before SQLite reads it. Disk bytes remain exact.
        // SAFETY: the allocation has `bytes.len() >= 20` writable bytes here.
        unsafe {
            allocation.add(18).write(1);
            allocation.add(19).write(1);
        }
    }
    let schema = c"main";
    // SAFETY: `conn.handle()` is live for this call; allocation and lengths meet
    // sqlite3_deserialize's contract. READONLY forbids image mutation and
    // FREEONCLOSE transfers allocation ownership to SQLite on success.
    let result = unsafe {
        rusqlite::ffi::sqlite3_deserialize(
            conn.handle(),
            schema.as_ptr(),
            allocation,
            deserialize_size,
            deserialize_size,
            rusqlite::ffi::SQLITE_DESERIALIZE_FREEONCLOSE
                | rusqlite::ffi::SQLITE_DESERIALIZE_READONLY,
        )
    };
    if result != rusqlite::ffi::SQLITE_OK {
        // FREEONCLOSE also requires SQLite to free the buffer before returning
        // from a failed sqlite3_deserialize call; do not free it a second time.
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(result),
            None,
        ));
    }
    Ok(())
}

/// Whether SQLite can read `bytes` in place ([`read_image_in_place`]): a
/// non-empty buffer aligned to eight bytes, as `sqlite3_malloc64` aligns one.
pub(crate) fn readable_in_place(bytes: &[u8]) -> bool {
    !bytes.is_empty() && (bytes.as_ptr() as usize).is_multiple_of(8)
}

/// Run `read` over a read-only in-memory database whose image is `bytes`, a
/// caller's private copy (the schema probe's main file and log), which SQLite
/// reads where it is: copying a whole database into a SQLite-owned buffer
/// first cost as much as reading it. Its WAL format bytes are normalized in
/// place, as [`deserialize_read_only`] normalizes its image's. `bytes` must be
/// [`readable_in_place`].
pub(crate) fn read_image_in_place<T>(
    bytes: &mut [u8],
    read: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    if !readable_in_place(bytes) {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
            None,
        ));
    }
    let (_, size) = deserialize_sizes(bytes.len())?;
    if bytes.len() >= 20 && bytes.starts_with(b"SQLite format 3\0") {
        bytes[18] = 1;
        bytes[19] = 1;
    }
    let conn = Connection::open_in_memory()?;
    let schema = c"main";
    // SAFETY: `conn.handle()` is live for this call, and `bytes` holds `size`
    // bytes that outlive `conn`, which is dropped before this function
    // returns. READONLY forbids SQLite from writing them; without FREEONCLOSE
    // or RESIZEABLE it neither frees nor reallocates them.
    let result = unsafe {
        rusqlite::ffi::sqlite3_deserialize(
            conn.handle(),
            schema.as_ptr(),
            bytes.as_mut_ptr(),
            size,
            size,
            rusqlite::ffi::SQLITE_DESERIALIZE_READONLY,
        )
    };
    if result != rusqlite::ffi::SQLITE_OK {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(result),
            None,
        ));
    }
    let answer = read(&conn);
    drop(conn);
    answer
}

fn deserialize_sizes(len: usize) -> rusqlite::Result<(u64, i64)> {
    let allocation_size = u64::try_from(len).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let image_size = i64::try_from(len).map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok((allocation_size, image_size))
}

fn validate_extraction_stamp(db_path: &Path, stamp: Option<String>) -> Result<()> {
    let Some(stamp) = stamp else {
        return Err(StoreError::InvalidExtractionStamp {
            path: db_path.to_path_buf(),
            issue: ExtractionStampIssue::Missing,
        });
    };
    let built = stamp
        .parse::<u64>()
        .map_err(|_| StoreError::InvalidExtractionStamp {
            path: db_path.to_path_buf(),
            issue: ExtractionStampIssue::Malformed {
                found: stamp.clone(),
            },
        })?;
    if built.to_string() != stamp {
        return Err(StoreError::InvalidExtractionStamp {
            path: db_path.to_path_buf(),
            issue: ExtractionStampIssue::Malformed { found: stamp },
        });
    }
    if built != CURRENT_EXTRACTION_VERSION {
        return Err(StoreError::InvalidExtractionStamp {
            path: db_path.to_path_buf(),
            issue: ExtractionStampIssue::Mismatch {
                expected: CURRENT_EXTRACTION_VERSION,
                found: built,
            },
        });
    }
    Ok(())
}

pub(crate) fn first_existing_database_artifact(paths: &IndexPaths) -> Result<Option<PathBuf>> {
    let db = paths.current_db();
    let mut artifacts = vec![db.clone()];
    artifacts.push(database_sidecar_path(&db, "-wal"));
    artifacts.push(database_sidecar_path(&db, "-shm"));
    for path in artifacts {
        match std::fs::symlink_metadata(&path) {
            Ok(_) => return Ok(Some(path)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(StoreError::InspectArtifact { path, source }),
        }
    }
    Ok(None)
}

/// Prove `conn`, which opened a WAL database in the normal locking mode, the
/// only connection that has the database open, and keep that so until it
/// closes: switch it to the exclusive locking mode and run one empty write
/// transaction, which in WAL mode takes the main file's EXCLUSIVE lock and
/// holds it from then on. Fails at once, without waiting, while any other
/// connection may have the database open; the error says why.
///
/// Every connection that has read a WAL database holds the main file's
/// SHARED lock until it closes, so getting EXCLUSIVE proves none does, and no
/// other connection's log or shared memory can be folded or removed under it.
/// SQLite takes the same lock when the last connection closes to decide that
/// it may fold the log and remove `-wal` and `-shm`. The locking mode changes
/// only after the WAL is open: set before, SQLite keeps the WAL index in heap
/// memory and never removes `-shm` on close. A connection that opened the
/// database but never read it holds no lock, and has no WAL state to lose.
fn prove_sole_connection(conn: &Connection) -> std::result::Result<(), String> {
    conn.busy_timeout(std::time::Duration::ZERO)
        .map_err(|error| error.to_string())?;
    let mode: String = conn
        .query_row("PRAGMA locking_mode=EXCLUSIVE", [], |row| row.get(0))
        .map_err(|error| error.to_string())?;
    if !mode.eq_ignore_ascii_case("exclusive") {
        return Err(format!("SQLite kept the {mode} locking mode"));
    }
    conn.execute_batch("BEGIN IMMEDIATE; COMMIT;")
        .map_err(|error| error.to_string())
}

/// Whether `error` is SQLite giving up on a lock another connection holds.
fn is_lock_contention(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// Append SQLite's sidecar suffix to the native database pathname without a
/// Unicode rendering round-trip, so both Unix byte paths and Windows wide paths
/// stay lossless.
///
/// Every sidecar path in this module MUST come from here. `Path::display()`
/// replaces each byte that is not valid UTF-8 with U+FFFD, so a sidecar name
/// built from that rendering points at a DIFFERENT file: the detection gates
/// would see a sidecar-free namespace while a committed `-wal` sat undetected
/// beside the database, and the strict `Current` read would then serve an index
/// missing every row that lives only in that log.
pub(crate) fn database_sidecar_path(db: &Path, suffix: &str) -> PathBuf {
    let mut native = db.as_os_str().to_os_string();
    native.push(suffix);
    PathBuf::from(native)
}

fn artifact_len(path: &Path) -> Result<Option<u64>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.len())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(StoreError::InspectArtifact {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Whether the database at `db_path` has no `-wal`, or one that is an empty
/// regular file, so the main file is the whole database. A log of any other
/// kind, a FIFO or a link among them, is not looked into here.
fn log_is_absent_or_empty(db_path: &Path) -> Result<bool> {
    let wal = database_sidecar_path(db_path, "-wal");
    match std::fs::symlink_metadata(&wal) {
        Ok(metadata) => Ok(metadata.file_type().is_file() && metadata.len() == 0),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(source) => Err(StoreError::InspectArtifact { path: wal, source }),
    }
}

fn first_existing_database_sidecar(paths: &IndexPaths) -> Result<Option<PathBuf>> {
    let db = paths.current_db();
    for path in [
        database_sidecar_path(&db, "-wal"),
        database_sidecar_path(&db, "-shm"),
    ] {
        if artifact_exists(&path)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn reject_missing_database_artifacts(paths: &IndexPaths, status: &ExtractionStatus) -> Result<()> {
    if status == &ExtractionStatus::Missing
        && let Some(path) = first_existing_database_artifact(paths)?
    {
        return Err(StoreError::MissingStateWithDatabase { path });
    }
    Ok(())
}

fn lockless_state_error(paths: &IndexPaths) -> Result<StoreError> {
    let status = Store::extraction_status(paths);
    if status == ExtractionStatus::Missing {
        reject_missing_database_artifacts(paths, &status)?;
        return Ok(StoreError::StateRejected { status });
    }
    if matches!(
        status,
        ExtractionStatus::Future { .. } | ExtractionStatus::Corrupt { .. }
    ) {
        return Ok(StoreError::StateRejected { status });
    }
    Ok(StoreError::StateWithoutPermanentLock {
        status,
        path: paths.permanent_lock(),
    })
}

fn artifact_exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(StoreError::InspectArtifact {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn configure_connection(conn: &Connection) -> rusqlite::Result<()> {
    configure_connection_waiting(conn, std::time::Duration::from_millis(5_000))
}

/// [`configure_connection`], waiting at most `lock_wait` for SQLite's locks.
fn configure_connection_waiting(
    conn: &Connection,
    lock_wait: std::time::Duration,
) -> rusqlite::Result<()> {
    // Order mirrors the upstream configureConnection exactly. busy_timeout must be
    // first so later file-touching pragmas wait instead of immediately failing.
    conn.busy_timeout(lock_wait)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(
        None,
        "journal_size_limit",
        // In range by construction; rusqlite has no `ToSql` for `u64`.
        i64::try_from(crate::queries::wal_valve_threshold_bytes()).unwrap_or(i64::MAX),
    )?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "cache_size", -64_000)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "mmap_size", 268_435_456_i64)?;
    Ok(())
}

fn configure_connection_for_rebuild(
    conn: &Connection,
    paths: &IndexPaths,
    lease: &IndexLease,
    db_path: &Path,
) -> Result<()> {
    let configure = |result: rusqlite::Result<()>| {
        result.map_err(|source| StoreError::Configure {
            path: db_path.to_path_buf(),
            source,
        })
    };

    lease.validate_exclusive(paths)?;
    configure(conn.busy_timeout(std::time::Duration::from_millis(5_000)))?;
    lease.validate_exclusive(paths)?;
    configure(conn.pragma_update(None, "foreign_keys", "ON"))?;
    lease.validate_exclusive(paths)?;
    configure(conn.pragma_update(None, "journal_mode", "WAL"))?;
    lease.validate_exclusive(paths)?;
    configure(conn.pragma_update(
        None,
        "journal_size_limit",
        // In range by construction; rusqlite has no `ToSql` for `u64`.
        i64::try_from(crate::queries::wal_valve_threshold_bytes()).unwrap_or(i64::MAX),
    ))?;
    lease.validate_exclusive(paths)?;
    configure(conn.pragma_update(None, "synchronous", "NORMAL"))?;
    lease.validate_exclusive(paths)?;
    configure(conn.pragma_update(None, "cache_size", -64_000))?;
    lease.validate_exclusive(paths)?;
    configure(conn.pragma_update(None, "temp_store", "MEMORY"))?;
    lease.validate_exclusive(paths)?;
    configure(conn.pragma_update(None, "mmap_size", 268_435_456_i64))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Monotonic per-process serial that keeps every temp name in this module unique.
    ///
    /// A wall-clock timestamp alone is NOT sufficient. `SystemTime::now()` has
    /// nanosecond resolution on Linux but is only updated at the system timer tick
    /// on Windows (~15.6 ms), so two tests running concurrently in threads of ONE
    /// process, hence one pid, can observe the SAME `as_nanos()` value. Every
    /// builder here already carries a per-callsite label EXCEPT the late-lock base
    /// below, which the serial makes unique by construction.
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    #[derive(Debug, PartialEq, Eq)]
    enum SnapshotKind {
        Directory,
        File(Vec<u8>),
        Symlink(PathBuf),
    }

    /// Windows `ERROR_LOCK_VIOLATION`.
    ///
    /// A byte-range lock taken through `File::try_lock` is ADVISORY on Unix, so
    /// an unrelated `read` of the locked file always succeeds there. On Windows
    /// the same lock is MANDATORY: any read overlapping the locked range is
    /// refused outright with this code. Renaming a locked file does not release
    /// the lock — the lock follows the handle — so a snapshot walking a
    /// namespace can meet a still-locked file under its new name.
    const ERROR_LOCK_VIOLATION: i32 = 33;

    /// Read one regular file's bytes for a snapshot, tolerating exactly one
    /// otherwise-fatal case: a mandatory Windows byte-range lock refusing a read
    /// of an EMPTY file.
    ///
    /// `len` is the length from the `symlink_metadata` already taken for this
    /// entry. Metadata queries are not byte-range-locked, so the length stays
    /// observable while the lock is held, and a zero-length file has exactly one
    /// possible content. Recording it as empty is therefore byte-exact AND
    /// independent of whether the lock happened to be held at snapshot time —
    /// which is what the equality assertions need, because a rejected
    /// write-capable open DROPS the exclusive lease it consumed, so two
    /// snapshots taken across that rejection observe the same file first locked
    /// and then unlocked. Creation, removal and kind changes are still detected
    /// because the entry is recorded exactly as the regular file it is.
    ///
    /// Every other read error still panics: a genuinely unreadable file is a
    /// real fault, and a non-empty locked file has content that cannot be
    /// observed at all, so silently substituting anything would be a lie.
    fn snapshot_file_bytes(path: &Path, len: u64) -> Vec<u8> {
        match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error)
                if cfg!(windows)
                    && len == 0
                    && error.raw_os_error() == Some(ERROR_LOCK_VIOLATION) =>
            {
                Vec::new()
            }
            Err(error) => panic!("snapshot read {}: {error}", path.display()),
        }
    }

    fn snapshot_tree(root: &Path) -> std::collections::BTreeMap<PathBuf, SnapshotKind> {
        fn walk(
            root: &Path,
            directory: &Path,
            out: &mut std::collections::BTreeMap<PathBuf, SnapshotKind>,
        ) {
            let mut paths = std::fs::read_dir(directory)
                .unwrap_or_else(|error| {
                    panic!("snapshot read_dir {}: {error}", directory.display())
                })
                .map(|entry| {
                    entry
                        .unwrap_or_else(|error| {
                            panic!("snapshot entry in {}: {error}", directory.display())
                        })
                        .path()
                })
                .collect::<Vec<_>>();
            paths.sort();
            for path in paths {
                let relative = path
                    .strip_prefix(root)
                    .unwrap_or_else(|error| panic!("snapshot strip {}: {error}", path.display()))
                    .to_path_buf();
                let metadata = std::fs::symlink_metadata(&path).unwrap_or_else(|error| {
                    panic!("snapshot metadata {}: {error}", path.display())
                });
                let file_type = metadata.file_type();
                let kind = if file_type.is_dir() {
                    SnapshotKind::Directory
                } else if file_type.is_file() {
                    SnapshotKind::File(snapshot_file_bytes(&path, metadata.len()))
                } else if file_type.is_symlink() {
                    SnapshotKind::Symlink(std::fs::read_link(&path).unwrap_or_else(|error| {
                        panic!("snapshot read_link {}: {error}", path.display())
                    }))
                } else {
                    panic!("snapshot unsupported entry kind: {}", path.display());
                };
                assert!(
                    out.insert(relative, kind).is_none(),
                    "duplicate snapshot path"
                );
                if file_type.is_dir() {
                    walk(root, &path, out);
                }
            }
        }

        let mut out = std::collections::BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    /// A database path that is a FIFO is refused before SQLite opens it,
    /// without waiting for a writer that never comes.
    #[cfg(unix)]
    #[test]
    fn a_fifo_database_is_refused_before_sqlite_opens_it() {
        let db = temp_db_path("fifo-open");
        crate::test_fifo::make_fifo(&db);
        let opened = db.clone();
        let result = crate::test_fifo::returns_without_blocking("Store::open", &db, move || {
            Store::open(&opened)
                .map(drop)
                .map_err(|error| error.to_string())
        });
        let _ = std::fs::remove_file(&db);
        let error = result.expect_err("a FIFO database must not open");
        assert!(error.contains("not a regular file"), "{error}");
    }

    /// The same for the read-only open a `Current` namespace is read through,
    /// whose SQLite open would wait in `open` itself for a FIFO's writer.
    #[cfg(unix)]
    #[test]
    fn a_fifo_database_is_refused_before_a_read_only_open() {
        let db = temp_db_path("fifo-read-only");
        crate::test_fifo::make_fifo(&db);
        let opened = db.clone();
        let result = crate::test_fifo::returns_without_blocking(
            "open_read_only_without_sidecars",
            &db,
            move || {
                open_read_only_without_sidecars(&opened)
                    .map(drop)
                    .map_err(|error| error.to_string())
            },
        );
        let _ = std::fs::remove_file(&db);
        let error = result.expect_err("a FIFO database must not open");
        assert!(error.contains("not a regular file"), "{error}");
    }

    /// A new, empty directory for one test, canonicalized, removed on drop.
    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "codegraph-conn-{label}-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A WAL database at `db` whose table `t` holds 1 to 1,000, checkpointed
    /// and closed, so no sidecar is left beside it.
    fn checkpointed_database(db: &Path) -> rusqlite::Result<()> {
        let conn = Connection::open(db)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(
            "CREATE TABLE t(x INTEGER);
             WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 1000)
             INSERT INTO t SELECT i FROM c;",
        )?;
        conn.pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
        drop(conn);
        Ok(())
    }

    /// The row count and sum of table `t`, read through the open a
    /// `Current` namespace is read through.
    fn rows_read_only(db: &Path) -> Result<(i64, i64)> {
        let conn = open_read_only_without_sidecars(db)?;
        conn.query_row("SELECT count(*), sum(x) FROM t", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(|source| StoreError::Open {
            path: db.to_path_buf(),
            source,
        })
    }

    /// The sidecars SQLite can leave beside `db` that are there.
    fn sidecars_beside(db: &Path) -> Vec<PathBuf> {
        ["-wal", "-shm", "-journal"]
            .into_iter()
            .map(|suffix| database_sidecar_path(db, suffix))
            .filter(|path| std::fs::symlink_metadata(path).is_ok())
            .collect()
    }

    /// Read the database at `db` (see [`checkpointed_database`]) and check
    /// that the open read every row of the main file and left its bytes, its
    /// modification time and its directory as they were.
    fn read_in_place(db: &Path) -> std::result::Result<(), String> {
        let modified = |path: &Path| {
            std::fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .map_err(|error| format!("mtime: {error}"))
        };
        let bytes = std::fs::read(db).map_err(|error| format!("read: {error}"))?;
        let mtime = modified(db)?;
        let rows = rows_read_only(db).map_err(|error| format!("{error:#}"))?;
        if rows != (1000, 500_500) {
            return Err(format!("read {rows:?}, not the main file's (1000, 500500)"));
        }
        let left = sidecars_beside(db);
        if !left.is_empty() {
            return Err(format!("left {left:?}"));
        }
        if std::fs::read(db).map_err(|error| format!("read: {error}"))? != bytes {
            return Err("changed the database's bytes".to_string());
        }
        if modified(db)? != mtime {
            return Err("changed the database's modification time".to_string());
        }
        Ok(())
    }

    /// The directories a database is read from in
    /// [`a_read_only_open_reads_the_database_whatever_its_path_spells`]: each
    /// a name that a `file:` URI must escape, or that a platform spells its own
    /// way, under `root`. Each `join` adds one component.
    fn database_directories(root: &Path) -> Vec<(String, PathBuf)> {
        let mut directories: Vec<(String, PathBuf)> = [
            "plain",
            "with space",
            "pct%41done",
            "pct%00x",
            "trail%",
            "hash#x",
            "amp&eq=1",
            "plus+semi;",
            "t~[b]{c}",
            "file%3Ax",
            "unicode-\u{4e2d}\u{6587}-\u{fc}",
        ]
        .into_iter()
        .map(|name| (name.to_string(), root.join(name)))
        .collect();
        let long = "l".repeat(60);
        let mut deep = root.to_path_buf();
        for _ in 0..5 {
            deep = deep.join(&long);
        }
        directories.push(("over 260 characters".to_string(), deep));
        #[cfg(unix)]
        for name in ["q?mark", "colon:x", "back\\slash", "file:"] {
            directories.push((name.to_string(), root.join(name)));
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt as _;
            directories.push((
                "bad\\xff\\xfe".to_string(),
                root.join(std::ffi::OsStr::from_bytes(b"bad\xff\xfe")),
            ));
        }
        directories
    }

    /// A read-only open reads the database at every path spelling: each name
    /// a `file:` URI has to escape (`%`, `#`, `?`, `&`, `=`, `+`, `;`, `:`,
    /// `\`, a space, non-ASCII and, on Linux, bytes that are not UTF-8), a
    /// directory named `file:`, and a path over 260 characters. Each is read
    /// canonicalized and as given: under the temporary directory as
    /// `std::env::temp_dir()` spells it, not canonicalized. On macOS that
    /// spelling goes through `/var`, a link to `/private/var`; on Windows it
    /// starts with a drive letter where the canonical one is verbatim
    /// (`\\?\`), and it can hold 8.3 short names. On Linux the temporary
    /// directory is usually no link, so the two spellings are one path there
    /// unless `TMPDIR` names a link. Every read sees the main file's rows and
    /// leaves the file and its directory as they were.
    #[test]
    fn a_read_only_open_reads_the_database_whatever_its_path_spells() {
        let root = ScratchDir::new("path-spellings");
        let given_root =
            std::env::temp_dir().join(root.0.file_name().expect("a named scratch directory"));
        let mut failures = Vec::new();
        for (label, directory) in database_directories(&root.0) {
            std::fs::create_dir_all(&directory)
                .unwrap_or_else(|error| panic!("create {label}: {error}"));
            // Built through the canonical root: on Windows that is verbatim,
            // where SQLite can create a database over 260 characters.
            let db = directory.join("codegraph.db");
            checkpointed_database(&db).unwrap_or_else(|error| panic!("build {label}: {error}"));
            let canonical = db
                .canonicalize()
                .unwrap_or_else(|error| panic!("canonicalize {label}: {error}"));
            let given = given_root.join(db.strip_prefix(&root.0).expect("under the scratch root"));
            let mut spellings = vec![("canonical", canonical)];
            // On Windows SQLite could not create a database at a drive-letter
            // path over 260 characters (run 47500809159), so that database is
            // read through its verbatim spelling only.
            if !(cfg!(windows) && label == "over 260 characters") {
                spellings.push(("as given", given));
            }
            for (spelling, path) in &spellings {
                if let Err(why) = read_in_place(path) {
                    failures.push(format!("{label} ({spelling}, {}): {why}", path.display()));
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// The same on Windows for the spellings of one directory that only
    /// Windows has: the plain drive-letter path, the drive's administrative
    /// share through `\\localhost`, and that share's verbatim `\\?\UNC\`
    /// form. A machine without the administrative share skips those two.
    #[cfg(windows)]
    #[test]
    fn a_read_only_open_reads_the_database_at_each_windows_spelling() {
        let root = ScratchDir::new("windows-spellings");
        let text = root.0.display().to_string();
        let plain = text
            .strip_prefix(r"\\?\")
            .expect("a canonical Windows path is verbatim");
        let (drive, rest) = (&plain[..1], &plain[2..]);
        let directories = [
            (
                "drive letter",
                PathBuf::from(plain).join("drive plain"),
                true,
            ),
            (
                "administrative share",
                PathBuf::from(format!(r"\\localhost\{drive}${rest}")).join("unc dir"),
                false,
            ),
            (
                "verbatim administrative share",
                PathBuf::from(format!(r"\\?\UNC\localhost\{drive}${rest}")).join("vunc dir"),
                false,
            ),
        ];
        let mut failures = Vec::new();
        for (label, directory, required) in directories {
            if let Err(error) = std::fs::create_dir_all(&directory) {
                assert!(!required, "create {label}: {error}");
                eprintln!("skipped {label}: create {}: {error}", directory.display());
                continue;
            }
            let db = directory.join("codegraph.db");
            checkpointed_database(&db).unwrap_or_else(|error| panic!("build {label}: {error}"));
            let canonical = db
                .canonicalize()
                .unwrap_or_else(|error| panic!("canonicalize {label}: {error}"));
            for (spelling, path) in [("as built", &db), ("canonical", &canonical)] {
                if let Err(why) = read_in_place(path) {
                    failures.push(format!("{label} ({spelling}, {}): {why}", path.display()));
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Beside a writer whose committed rows are still in the write-ahead log
    /// only, a read-only open reads the main file: the rows of the last
    /// checkpoint. It leaves the log as long as it was and creates no shared
    /// memory file: none beside a writer in SQLite's exclusive locking mode,
    /// which keeps its log index in its own memory.
    #[test]
    fn a_read_only_open_beside_a_live_writer_reads_the_main_file_only() {
        let root = ScratchDir::new("live-writer");
        for exclusive in [false, true] {
            let db = root.0.join(format!("exclusive-{exclusive}.db"));
            checkpointed_database(&db).unwrap();
            let writer = Connection::open(&db).unwrap();
            if exclusive {
                writer
                    .pragma_update(None, "locking_mode", "EXCLUSIVE")
                    .unwrap();
            }
            writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
            writer
                .execute("INSERT INTO t SELECT x FROM t LIMIT 500", [])
                .unwrap();
            let written: i64 = writer
                .query_row("SELECT count(*) FROM t", [], |row| row.get(0))
                .unwrap();
            assert_eq!(written, 1500, "the writer's own view");
            let wal = database_sidecar_path(&db, "-wal");
            let shm = database_sidecar_path(&db, "-shm");
            let len = |path: &Path| std::fs::metadata(path).map(|metadata| metadata.len()).ok();
            let (wal_before, shm_before) = (len(&wal), len(&shm));
            assert!(
                wal_before.is_some_and(|len| len > 0),
                "the writer's rows are in the log"
            );
            assert_eq!(
                shm_before.is_none(),
                exclusive,
                "a writer in the exclusive locking mode has no shared memory file"
            );

            assert_eq!(
                rows_read_only(&db).unwrap(),
                (1000, 500_500),
                "exclusive {exclusive}: the main file's rows"
            );
            assert_eq!(len(&wal), wal_before, "exclusive {exclusive}: the log");
            assert_eq!(
                len(&shm),
                shm_before,
                "exclusive {exclusive}: shared memory"
            );
            drop(writer);
        }
    }

    /// A database path holding a NUL byte is refused as SQLite's open of the
    /// path refuses it: `rusqlite` cannot hand it to SQLite. It never opens
    /// the file the path names before the NUL.
    #[test]
    fn a_database_path_with_a_nul_byte_is_refused() {
        let root = ScratchDir::new("nul-path");
        let db = root.0.join("a");
        checkpointed_database(&db).unwrap();
        let mut with_nul = db.as_os_str().to_os_string();
        with_nul.push("\0b");
        let error = rows_read_only(Path::new(&with_nul))
            .expect_err("a path with a NUL byte names no file SQLite can open");
        assert!(
            matches!(
                &error,
                StoreError::Open {
                    source: rusqlite::Error::NulError(_),
                    ..
                }
            ),
            "{error:?}"
        );
    }

    /// What `run` returned, and the bytes of database images this thread read
    /// into memory while it ran.
    fn image_bytes_read_by<T>(run: impl FnOnce() -> T) -> (T, u64) {
        let before = IMAGE_BYTES_READ.with(std::cell::Cell::get);
        let value = run();
        (value, IMAGE_BYTES_READ.with(std::cell::Cell::get) - before)
    }

    fn lease_deadline() -> Instant {
        Instant::now() + std::time::Duration::from_secs(5)
    }

    /// A read open and a status open of a `Current` index read no image of
    /// its database into memory, and neither do the queries run through them.
    #[test]
    fn a_read_or_status_open_reads_no_database_image() {
        let project = CurrentProject::new("image-free-read");
        let len = std::fs::metadata(project.paths.current_db()).unwrap().len();
        assert!(len > 0, "the database has pages");

        let (files, read) = image_bytes_read_by(|| {
            let store = Store::open_for_read(&project.paths, lease_deadline(), || false).unwrap();
            store.all_files().unwrap().len()
        });
        assert_eq!(files, 0);
        assert_eq!(read, 0, "a read open of a {len}-byte database");
        let (status, read) = image_bytes_read_by(|| {
            let opened =
                Store::open_for_status(&project.paths, lease_deadline(), || false).unwrap();
            opened.store().unwrap().all_files().unwrap();
            opened.status
        });
        assert_eq!(status, Some(ExtractionStatus::Current));
        assert_eq!(read, 0, "a status open of a {len}-byte database");
    }

    /// A sync's write open of a `Current` index reads no image of its
    /// database where no write-ahead log sits beside it, or an empty one.
    /// Beside a log holding committed frames it reads the database with them,
    /// for the schema they may record (OD-19).
    #[test]
    fn a_sync_reads_a_database_image_only_beside_a_log_with_frames() {
        let project = CurrentProject::new("image-free-sync");
        let db = project.paths.current_db();
        let sync = || {
            let lease =
                IndexLease::acquire_exclusive_existing(&project.paths, lease_deadline(), || false)
                    .unwrap();
            match Store::open_for_write(&project.paths, lease, StoreWritePurpose::IncrementalSync)
                .unwrap()
            {
                StoreWriteOpen::Current(store) => drop(store),
                other => panic!("not a Current writer: {other:?}"),
            }
        };

        let ((), read) = image_bytes_read_by(sync);
        assert_eq!(read, 0, "without a log");
        let wal = database_sidecar_path(&db, "-wal");
        assert!(
            !wal.exists(),
            "the sync's writer folded its log as it closed"
        );
        std::fs::write(&wal, b"").unwrap();
        let ((), read) = image_bytes_read_by(sync);
        assert_eq!(read, 0, "beside an empty log");

        let writer = Connection::open(&db).unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        writer
            .execute(
                "INSERT INTO project_metadata (key, value, updated_at) VALUES ('x', 'y', 0)",
                [],
            )
            .unwrap();
        assert!(
            std::fs::metadata(&wal).unwrap().len() > 0,
            "a log with frames"
        );
        let ((), read) = image_bytes_read_by(sync);
        assert!(
            read > 0,
            "beside a log with frames the schema is read with them"
        );
        drop(writer);
    }

    fn temp_db_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "codegraph-conn-{label}-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn pragmas_match_upstream_connection_settings() {
        let conn = Connection::open_in_memory().unwrap();
        configure_connection(&conn).unwrap();

        assert_eq!(
            conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("PRAGMA synchronous", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("PRAGMA journal_size_limit", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            256 * 1024 * 1024
        );
        assert_eq!(
            conn.query_row("PRAGMA cache_size", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            -64_000
        );
        assert_eq!(
            conn.query_row("PRAGMA temp_store", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[test]
    fn rebuild_connection_sets_journal_size_limit_under_exclusive_authority() {
        let project = std::env::temp_dir().join(format!(
            "codegraph-conn-rebuild-pragmas-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&project).unwrap();
        let paths = IndexPaths::resolve(&project, None).unwrap();
        let lease = IndexLease::acquire_or_create_exclusive(
            &paths,
            std::time::Instant::now() + std::time::Duration::from_secs(1),
            || false,
        )
        .unwrap();
        let db_path = paths.current_db();
        let conn = Connection::open(&db_path).unwrap();

        configure_connection_for_rebuild(&conn, &paths, &lease, &db_path).unwrap();

        assert_eq!(
            conn.query_row("PRAGMA journal_size_limit", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            256 * 1024 * 1024
        );
        drop(conn);
        drop(lease);
        std::fs::remove_dir_all(project).unwrap();
    }

    #[test]
    fn wal_size_path_stat_distinguishes_missing_from_inspection_failure() {
        let missing = temp_db_path("missing-wal-stat");
        assert_eq!(Store::wal_size_bytes_for_path(&missing).unwrap(), 0);

        let invalid_db = PathBuf::from("\0");
        assert!(matches!(
            Store::wal_size_bytes_for_path(&invalid_db),
            Err(StoreError::InspectArtifact { .. })
        ));
    }

    /// W5-09f: the image read into SQLite's buffer is the file's bytes, and
    /// a file that is longer or shorter than the length read first fails the
    /// read instead of yielding a torn image.
    #[test]
    fn a_database_image_is_the_files_bytes_read_once() {
        let bytes: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let image = read_image_of_len(&mut bytes.as_slice(), bytes.len()).unwrap();
        assert_eq!(image.bytes(), bytes.as_slice());
        let grew = read_image_of_len(&mut bytes.as_slice(), bytes.len() - 1)
            .err()
            .expect("a longer file fails");
        assert_eq!(grew.to_string(), "database changed while it was read");
        let shrank = read_image_of_len(&mut bytes.as_slice(), bytes.len() + 1)
            .err()
            .expect("a shorter file fails");
        assert_eq!(shrank.kind(), std::io::ErrorKind::UnexpectedEof);
        let empty = read_image_of_len(&mut [].as_slice(), 0).unwrap();
        let mut conn = Connection::open_in_memory().unwrap();
        assert!(matches!(
            deserialize_read_only(&mut conn, empty),
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::OutOfMemory
        ));
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn impossible_deserialize_size_is_rejected_before_ownership_bearing_allocation() {
        assert!(matches!(
            deserialize_sizes(usize::MAX),
            Err(rusqlite::Error::InvalidQuery)
        ));
    }

    #[test]
    fn open_creates_parent_dir_migrates_and_exposes_accessors() {
        let base = std::env::temp_dir().join(format!(
            "codegraph-conn-open-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db_path = base.join("nested").join("graph.db");
        let store = Store::open(&db_path).expect("open creates nested dirs and migrates");

        assert!(db_path.exists(), "db file created");
        assert_eq!(store.path(), db_path.as_path());
        assert_eq!(
            store.schema_version().unwrap(),
            crate::migrations::CURRENT_SCHEMA_VERSION
        );
        assert_eq!(
            store
                .connection()
                .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                .unwrap()
                .to_lowercase(),
            "wal"
        );

        drop(store);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reopening_existing_db_keeps_schema_version() {
        let db_path = temp_db_path("reopen");
        let v1 = Store::open(&db_path).unwrap().schema_version().unwrap();
        let v2 = Store::open(&db_path).unwrap().schema_version().unwrap();
        assert_eq!(v1, v2);
        assert_eq!(v1, crate::migrations::CURRENT_SCHEMA_VERSION);

        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(database_sidecar_path(&db_path, ext));
        }
    }

    #[test]
    #[cfg(unix)]
    fn open_on_unwritable_path_surfaces_open_error() {
        let bogus = Path::new("/proc/definitely-not-writable/graph.db");
        match Store::open(bogus) {
            Ok(_) => panic!("open must fail on an unwritable location"),
            Err(err) => {
                let msg = err.to_string();
                assert!(
                    matches!(err, StoreError::CreateDir { .. } | StoreError::Open { .. }),
                    "unexpected error variant: {msg}"
                );
            }
        }
    }

    #[test]
    fn open_on_a_non_sqlite_file_surfaces_migrate_error() {
        let base = std::env::temp_dir().join(format!(
            "codegraph-conn-garbage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("graph.db");
        std::fs::write(&db_path, b"this is not a sqlite database at all").unwrap();

        let Err(err) = Store::open(&db_path) else {
            panic!("a non-sqlite file must fail to open+migrate");
        };
        assert!(
            matches!(
                err,
                StoreError::Configure { .. } | StoreError::Migrate { .. } | StoreError::Open { .. }
            ),
            "a corrupt db must surface a Configure/Migrate/Open error, got: {err}"
        );
        assert!(err.to_string().contains(&db_path.display().to_string()));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn open_when_db_path_is_a_directory_surfaces_open_error() {
        let base = std::env::temp_dir().join(format!(
            "codegraph-conn-dbdir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db_path = base.join("graph.db");
        std::fs::create_dir_all(&db_path).unwrap();

        let Err(err) = Store::open(&db_path) else {
            panic!("opening a directory as a db file must fail");
        };
        assert!(
            matches!(err, StoreError::Open { .. } | StoreError::Configure { .. }),
            "a directory db path must surface an Open/Configure error, got: {err}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn open_when_parent_is_a_file_surfaces_create_dir_error() {
        let base = std::env::temp_dir().join(format!(
            "codegraph-conn-fileparent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let blocker = base.join("blocker");
        std::fs::write(&blocker, b"i am a file, not a directory").unwrap();
        let db_path = blocker.join("nested").join("graph.db");

        let Err(err) = Store::open(&db_path) else {
            panic!("creating a dir under a regular file must fail at CreateDir");
        };
        assert!(
            matches!(err, StoreError::CreateDir { .. }),
            "unexpected error variant: {err}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn store_error_messages_name_the_path_for_each_variant() {
        let p = PathBuf::from("/tmp/x.db");
        let io_err = || std::io::Error::other("boom");
        let sql_err = || rusqlite::Error::InvalidQuery;

        let create = StoreError::CreateDir {
            path: p.clone(),
            source: io_err(),
        };
        assert!(create.to_string().contains("/tmp/x.db"));
        let open = StoreError::Open {
            path: p.clone(),
            source: sql_err(),
        };
        assert!(open.to_string().contains("/tmp/x.db"));
        let configure = StoreError::Configure {
            path: p.clone(),
            source: sql_err(),
        };
        assert!(configure.to_string().contains("/tmp/x.db"));
        let migrate = StoreError::Migrate {
            path: p,
            source: sql_err(),
        };
        assert!(migrate.to_string().contains("/tmp/x.db"));
    }

    #[test]
    fn current_writer_revalidates_lock_at_the_last_pre_open_checkpoint() {
        fn deadline() -> Instant {
            Instant::now() + std::time::Duration::from_secs(5)
        }

        let base = std::env::temp_dir().join(format!(
            "codegraph-conn-late-lock-replacement-{}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&base).unwrap();
        let project = base.canonicalize().unwrap();
        let paths = IndexPaths::resolve(&project, None).unwrap();
        let initial = IndexLease::create_exclusive(&paths, deadline(), || false).unwrap();
        let fixture = Store::open(&paths.current_db()).unwrap();
        fixture
            .set_project_metadata(
                EXTRACTION_VERSION_KEY,
                &CURRENT_EXTRACTION_VERSION.to_string(),
            )
            .unwrap();
        fixture.restore_default_pragmas().unwrap();
        drop(fixture);
        let state = serde_json::json!({
            "sequence": 1,
            "storageProtocol": crate::CURRENT_STORAGE_PROTOCOL,
            "extractionVersion": CURRENT_EXTRACTION_VERSION,
            "phase": "current",
            "projectIdentity": paths.project_identity(),
            "checksum": crate::checksum_hex(
                1,
                crate::CURRENT_STORAGE_PROTOCOL,
                CURRENT_EXTRACTION_VERSION,
                "current",
                paths.project_identity(),
            ),
        });
        std::fs::write(&paths.state_slots()[0], serde_json::to_vec(&state).unwrap()).unwrap();
        drop(initial);
        let lease = IndexLease::acquire_exclusive_existing(&paths, deadline(), || false).unwrap();
        let displaced = paths.current_root().join("displaced-at-write-open.lock");
        let expected_after_replacement = std::cell::RefCell::new(None);

        let error =
            Store::open_for_write_with(&paths, lease, StoreWritePurpose::CurrentMutation, || {
                std::fs::rename(paths.permanent_lock(), &displaced).unwrap();
                std::fs::write(paths.permanent_lock(), b"late replacement").unwrap();
                expected_after_replacement.replace(Some(snapshot_tree(&project)));
            })
            .expect_err("late lock replacement must prevent write-capable SQLite open");
        assert!(matches!(
            error,
            StoreError::LeaseValidation(IndexLeaseValidationError::PermanentLockChanged { .. })
        ));
        assert_eq!(
            snapshot_tree(&project),
            expected_after_replacement
                .into_inner()
                .expect("checkpoint captured post-replacement tree"),
            "rejection must not mutate any byte after the deterministic replacement checkpoint"
        );

        let _ = std::fs::remove_dir_all(base);
    }

    /// A `Current` namespace in a new temp project (removed on drop).
    struct CurrentProject {
        base: PathBuf,
        paths: IndexPaths,
    }

    impl CurrentProject {
        fn new(label: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "codegraph-conn-{label}-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&base).unwrap();
            let paths = IndexPaths::resolve(&base.canonicalize().unwrap(), None).unwrap();
            let deadline = Instant::now() + std::time::Duration::from_secs(5);
            let initial = IndexLease::create_exclusive(&paths, deadline, || false).unwrap();
            let fixture = Store::open(&paths.current_db()).unwrap();
            fixture
                .set_project_metadata(
                    EXTRACTION_VERSION_KEY,
                    &CURRENT_EXTRACTION_VERSION.to_string(),
                )
                .unwrap();
            fixture.restore_default_pragmas().unwrap();
            drop(fixture);
            let identity = paths.project_identity();
            let protocol = crate::CURRENT_STORAGE_PROTOCOL;
            let state = serde_json::json!({
                "sequence": 1,
                "storageProtocol": protocol,
                "extractionVersion": CURRENT_EXTRACTION_VERSION,
                "phase": "current",
                "projectIdentity": identity,
                "checksum": crate::checksum_hex(
                    1, protocol, CURRENT_EXTRACTION_VERSION, "current", identity,
                ),
            });
            std::fs::write(&paths.state_slots()[0], serde_json::to_vec(&state).unwrap()).unwrap();
            drop(initial);
            Self { base, paths }
        }
    }

    impl Drop for CurrentProject {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    /// The recovery removes nothing by path: a sidecar still there after its
    /// connection closed (here a `-shm` that `after_close` writes, as a
    /// connection opened since would) is left as it is, and the recovery
    /// reports that the namespace is not free of sidecars.
    #[test]
    fn a_recovery_leaves_a_sidecar_that_appears_after_its_close() {
        let project = CurrentProject::new("recovery-after-close");
        let db = project.paths.current_db();
        let shm = database_sidecar_path(&db, "-shm");
        std::fs::write(database_sidecar_path(&db, "-wal"), b"").unwrap();
        std::fs::write(&shm, b"").unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);

        let mut gone_at_close = None;
        let recovered = Store::recover_stale_current_sidecars_with(
            &project.paths,
            deadline,
            || false,
            LockWait::Ordinary,
            || {},
            || {
                gone_at_close = Some(!shm.exists());
                std::fs::write(&shm, b"a connection opened since").unwrap();
            },
        );
        assert!(
            matches!(recovered, Ok(SidecarRecovery::Declined)),
            "{recovered:?}"
        );
        assert_eq!(gone_at_close, Some(true), "SQLite kept -shm at the close");
        assert_eq!(
            std::fs::read(&shm).unwrap(),
            b"a connection opened since",
            "the recovery removed a sidecar by path"
        );
    }

    /// Write the `-wal` and `-shm` a connection that closed without folding
    /// its log leaves beside `project`'s database, and return their paths.
    fn leave_sidecars(project: &CurrentProject) -> [PathBuf; 2] {
        let db = project.paths.current_db();
        let sidecars = [
            database_sidecar_path(&db, "-wal"),
            database_sidecar_path(&db, "-shm"),
        ];
        for sidecar in &sidecars {
            std::fs::write(sidecar, b"").unwrap();
        }
        sidecars
    }

    /// A recovery that finds no sidecar to begin with reports that there is
    /// none, and opens nothing.
    #[test]
    fn a_recovery_that_finds_no_sidecar_says_so() {
        let project = CurrentProject::new("recovery-no-sidecar");
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let mut opened = false;
        let recovered = Store::recover_stale_current_sidecars_with(
            &project.paths,
            deadline,
            || false,
            LockWait::Until(deadline),
            || opened = true,
            || {},
        );
        assert!(
            matches!(recovered, Ok(SidecarRecovery::NoSidecar)),
            "{recovered:?}"
        );
        assert!(!opened, "the recovery opened a database without sidecars");
    }

    /// Sidecars gone by the time the recovery holds the exclusive lease, as
    /// when the recovery of a concurrent request folded them while this one
    /// waited for it, leave nothing to fold: the recovery reports that there
    /// is no sidecar, and never opens the database for writing.
    #[test]
    fn a_recovery_that_finds_the_sidecars_gone_under_its_lease_opens_nothing() {
        let project = CurrentProject::new("recovery-gone-under-lease");
        let sidecars = leave_sidecars(&project);
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        // The lease acquisition asks `cancelled` first, before it tries the
        // lock: the sidecars were there when the recovery looked, and are gone
        // when it holds the lease.
        let mut first = true;
        let mut opened = false;
        let recovered = Store::recover_stale_current_sidecars_with(
            &project.paths,
            deadline,
            || {
                if std::mem::take(&mut first) {
                    for sidecar in &sidecars {
                        std::fs::remove_file(sidecar).unwrap();
                    }
                }
                false
            },
            LockWait::Until(deadline),
            || opened = true,
            || {},
        );
        assert!(
            matches!(recovered, Ok(SidecarRecovery::NoSidecar)),
            "{recovered:?}"
        );
        assert!(
            !opened,
            "the recovery opened the database for writing with no sidecar to fold"
        );
    }

    /// Two recoveries at once. The first holds the exclusive lease, folds the
    /// log and closes, and SQLite removes both sidecars; it keeps the lease
    /// until the second is done. The second found the sidecars when it
    /// looked, then waited for the lease until its deadline: it reports that
    /// there is no sidecar any more, so its read opens the index again, and
    /// the first that it folded them.
    #[test]
    fn a_recovery_whose_lease_wait_ends_after_another_folded_reports_no_sidecar() {
        use std::sync::mpsc;
        const WAIT: std::time::Duration = std::time::Duration::from_secs(20);
        let project = CurrentProject::new("recovery-concurrent");
        let sidecars = leave_sidecars(&project);
        let (holds_tx, holds_rx) = mpsc::channel::<()>();
        let (looked_tx, looked_rx) = mpsc::channel::<()>();
        let (closed_tx, closed_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();

        let first = std::thread::spawn({
            let paths = project.paths.clone();
            move || {
                let deadline = Instant::now() + WAIT;
                Store::recover_stale_current_sidecars_with(
                    &paths,
                    deadline,
                    || false,
                    LockWait::Until(deadline),
                    || {
                        // Holding the lease: let the second look and wait.
                        holds_tx.send(()).unwrap();
                        looked_rx.recv_timeout(WAIT).expect("the second looked");
                    },
                    || {
                        closed_tx.send(()).unwrap();
                        done_rx.recv_timeout(WAIT).expect("the second finished");
                    },
                )
            }
        });
        holds_rx
            .recv_timeout(WAIT)
            .expect("the first holds the lease");

        // The deadline has passed by the first busy try of the lock, which
        // the first recovery holds throughout.
        let deadline = Instant::now();
        let mut asked = 0;
        let second = Store::recover_stale_current_sidecars_with(
            &project.paths,
            deadline,
            || {
                asked += 1;
                match asked {
                    // Asked before the lock is tried: the sidecars were there.
                    1 => looked_tx.send(()).unwrap(),
                    2 => closed_rx.recv_timeout(WAIT).expect("the first closed"),
                    _ => {}
                }
                false
            },
            LockWait::Until(deadline),
            || panic!("the second recovery opened the database for writing"),
            || {},
        );
        done_tx.send(()).unwrap();
        let first = first.join().unwrap();

        assert!(
            matches!(second, Ok(SidecarRecovery::NoSidecar)),
            "{second:?}"
        );
        assert!(matches!(first, Ok(SidecarRecovery::Folded)), "{first:?}");
        for sidecar in &sidecars {
            assert!(!sidecar.exists(), "{} is still there", sidecar.display());
        }
    }

    /// Beside the uninit tombstone, an outdated or a replaced index's refusal
    /// names `init` and not the `sync` its own message names; without the
    /// tombstone, and for every other refusal, the store's message stands.
    #[test]
    fn a_refusal_beside_the_uninit_tombstone_names_init() {
        let project = std::env::temp_dir().join(format!(
            "codegraph-conn-tombstoned-refusal-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&project).unwrap();
        let paths = IndexPaths::resolve(&project, None).unwrap();
        std::fs::create_dir_all(paths.current_root()).unwrap();
        let rejected = |status| StoreError::StateRejected { status };
        let outdated = rejected(ExtractionStatus::Outdated { built: 1 });
        let replaced = rejected(ExtractionStatus::Replaced {
            reason: ReplacedReason::BindingMismatch,
        });
        let others = [
            rejected(ExtractionStatus::Building {
                built: CURRENT_EXTRACTION_VERSION,
            }),
            rejected(ExtractionStatus::Uninitialized),
            StoreError::CurrentTombstoned {
                path: paths.tombstone(),
            },
        ];
        for refusal in [&outdated, &replaced].into_iter().chain(&others) {
            assert_eq!(refusal_beside_the_uninit_tombstone(&paths, refusal), None);
        }
        assert!(outdated.to_string().contains("run `codegraph sync`"));

        std::fs::write(paths.tombstone(), b"uninitialized\n").unwrap();
        for (refusal, status) in [(&outdated, "outdated"), (&replaced, "replaced")] {
            let message = refusal_beside_the_uninit_tombstone(&paths, refusal)
                .unwrap_or_else(|| panic!("{refusal} names its own recovery"));
            assert!(
                message.starts_with(&format!(
                    "state-gated Store open rejected index state {status}"
                )),
                "{message}"
            );
            assert!(
                message.ends_with(
                    "and still carries an uninit tombstone; run `codegraph init` to rebuild it"
                ),
                "{message}"
            );
            assert!(!message.contains("codegraph sync"), "{message}");
        }
        for refusal in &others {
            assert_eq!(refusal_beside_the_uninit_tombstone(&paths, refusal), None);
        }
        std::fs::remove_dir_all(&project).unwrap();
    }
}
