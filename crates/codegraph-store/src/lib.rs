pub mod change_log;
pub mod connection;
mod database_binding;
mod file_identity;
pub mod index_lease;
pub mod index_state;
pub mod index_state_publisher;
pub mod migrations;
pub mod queries;
pub mod rebuild;
pub mod schema;
mod schema_probe;
pub mod sqlite_open_guidance;
#[cfg(all(test, unix))]
#[path = "../../codegraph-core/src/test_fifo.rs"]
mod test_fifo;
#[cfg(feature = "test-hooks")]
pub mod test_support;
pub mod uninit;
pub mod viewer;
pub mod wsl_shared_index;

pub use change_log::{
    ChangeSet, DEFAULT_CHANGE_LOG_CAP, EdgeImage, FileImage, NodeImage, RefImage, RowChanges,
    SynthesizedEdge,
};
pub use connection::{
    ExtractionStampIssue, STALE_SIDECAR_RECOVERY_WAIT, SchemaVersionReadError, SidecarRecovery,
    Store, StoreError, StoreStatusOpen, StoreWriteAuthorization, StoreWriteOpen, StoreWritePurpose,
    refusal_beside_the_uninit_tombstone,
};
pub use database_binding::NAMESPACE_BINDING_KEY;
pub use file_identity::{PathIdentity, path_still_names_file};
pub use index_lease::{IndexLease, IndexLeaseError, IndexLeaseValidationError};
pub use index_state::{
    AuthoritativeSlot, CURRENT_EXTRACTION_VERSION, CURRENT_STORAGE_PROTOCOL, CorruptReason,
    EXTRACTION_VERSION_KEY, ExtractionStatus, IndexStateClassification, ReplacedReason,
    SlotOutcome, StatePhase, StateSlotRecord, canonical_checksum_payload, checksum_hex, classify,
    classify_slots,
};
pub use index_state_publisher::{
    ParentSyncStatus, PublishedState, StatePublishError, publish_index_state,
};
pub use queries::{
    CODEGRAPH_NO_WAL_DEFER, CODEGRAPH_WAL_VALVE_MB, DEFAULT_WAL_VALVE_MB, import_path_keys,
    reference_name_tail, route_module_path, route_module_stem, wal_valve_threshold_bytes,
};
pub use rebuild::{
    ActiveFullRebuild, FullRebuild, RebuildError, RebuildKind, begin_auto_init_rebuild,
    begin_full_rebuild, refuse_newer_schema_before_rebuild, refuse_tombstoned_before_rebuild,
    resume_full_rebuild,
};
pub use sqlite_open_guidance::{
    damaged_namespace_recovery, sqlite_open_guidance, sqlite_open_guidance_removes_files,
};
pub use uninit::{UninitError, UninitOutcome, uninit_index, uninit_index_with_drain};
pub use viewer::{FilePairEdgeRow, RoutingRow, TopCallingFile};
pub use wsl_shared_index::wsl_shared_index_guidance;
