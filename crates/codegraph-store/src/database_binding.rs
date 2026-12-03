//! The binding that ties an index's database to the state slot that published
//! it.
//!
//! A state slot names its project by an identity taken from the project
//! directory, so a slot brought in from another tree is refused as an owner
//! mismatch. The database beside it carries no such tie of its own: another
//! tree's `codegraph.db` renamed over the namespace's own (a pull that writes a
//! tracked `.codegraph/codegraph.db`, say) would be served as the project's
//! index. So every full rebuild draws a new binding of 128 random bits,
//! records it in the new database under [`NAMESPACE_BINDING_KEY`] before the
//! extraction stamp is checkpointed into the main file, and publishes it with
//! `phase=current` as the state slot's `databaseBinding`. A `Current` open
//! accepts the database only when the two are equal; a database whose binding
//! differs or is missing, or that lost its extraction stamp, is
//! [`crate::ExtractionStatus::Replaced`].
//!
//! The slot checksum does not cover the field, so a release without bindings
//! reads a bound slot unchanged, and this one reads that release's slots as
//! unbound. An unbound `Current` slot is served as before; the first writable
//! open (an incremental sync, a catch-up) binds it under its exclusive lease:
//! a new binding into the database, a checkpoint into the main file, a
//! `Current -> Current` publication naming it, then the removal of the
//! unbound slot that publication succeeded. Kept, that slot would serve any
//! database once the bound one is gone; a writable open after a crash
//! between the two removes it. Read-only opens never write a binding.

/// The `project_metadata` key under which a database records its binding.
/// Single source of truth for the key spelling.
pub const NAMESPACE_BINDING_KEY: &str = "namespace_binding";

/// Random bytes in one binding.
const BINDING_BYTES: usize = 16;

/// A new binding: 128 bits from the operating system's random number
/// generator, as 32 lowercase hex digits.
pub(crate) fn generate() -> Result<String, getrandom::Error> {
    let mut bytes = [0_u8; BINDING_BYTES];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Whether `value` has the shape [`generate`] returns. A state slot or a
/// database naming anything else names no binding either side could match.
pub(crate) fn is_well_formed(value: &str) -> bool {
    value.len() == BINDING_BYTES * 2
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use codegraph_core::IndexPaths;
    use rusqlite::{Connection, OptionalExtension};

    use super::*;
    use crate::connection::{SqliteImage, deserialize_read_only};
    use crate::index_state_publisher::bind_current_index_state;
    use crate::{
        AuthoritativeSlot, CURRENT_EXTRACTION_VERSION, CURRENT_STORAGE_PROTOCOL,
        EXTRACTION_VERSION_KEY, ExtractionStatus, IndexLease, RebuildKind, ReplacedReason,
        SlotOutcome, StatePhase, StatePublishError, Store, StoreError, StoreWriteOpen,
        StoreWritePurpose, begin_full_rebuild, checksum_hex, classify, publish_index_state,
        resume_full_rebuild, uninit_index,
    };

    struct TempProject(PathBuf);

    impl TempProject {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "codegraph-binding-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&path).expect("create binding unit project");
            Self(path.canonicalize().expect("canonicalize binding project"))
        }

        fn paths(&self) -> IndexPaths {
            IndexPaths::resolve(&self.0, None).expect("resolve binding unit paths")
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    /// A complete index of `kind`, built through the real rebuild finalizer.
    fn rebuild(paths: &IndexPaths, kind: RebuildKind) {
        let rebuild = begin_full_rebuild(paths, kind, deadline(), || false)
            .expect("begin a rebuild")
            .open_store()
            .expect("open the rebuild target");
        rebuild
            .set_project_metadata("indexed_with_version", "test")
            .expect("write a metadata row");
        rebuild.finish().expect("finish the rebuild");
    }

    fn indexed(label: &str) -> (TempProject, IndexPaths) {
        let project = TempProject::new(label);
        let paths = project.paths();
        rebuild(&paths, RebuildKind::ExplicitInit);
        (project, paths)
    }

    fn authority(paths: &IndexPaths) -> AuthoritativeSlot {
        classify(paths)
            .authoritative()
            .cloned()
            .expect("an authoritative state slot")
    }

    /// Both slot files, as bytes.
    fn slot_bytes(paths: &IndexPaths) -> [Option<Vec<u8>>; 2] {
        paths.state_slots().map(|slot| std::fs::read(slot).ok())
    }

    /// The binding the database's main file records, read the way the read
    /// gate reads it: from the file's bytes, without opening the file.
    fn recorded_binding(paths: &IndexPaths) -> Option<String> {
        let bytes = std::fs::read(paths.current_db()).expect("read the database");
        let mut conn = Connection::open_in_memory().expect("in-memory handle");
        deserialize_read_only(&mut conn, SqliteImage::copy_from(&bytes).expect("image"))
            .expect("deserialize the database");
        conn.query_row(
            "SELECT value FROM project_metadata WHERE key = ?1",
            [NAMESPACE_BINDING_KEY],
            |row| row.get(0),
        )
        .optional()
        .expect("read namespace_binding")
    }

    /// Rewrites the authoritative slot as a release before bindings wrote it:
    /// the same six fields and checksum, and `extra` in place of the binding.
    fn rewrite_binding(paths: &IndexPaths, extra: &str) {
        let slot = authority(paths);
        let record = &slot.record;
        let bytes = format!(
            "{{\"sequence\":{},\"storageProtocol\":{},\"extractionVersion\":{},\"phase\":\"{}\",\
             \"projectIdentity\":\"{}\",\"checksum\":\"{}\"{extra}}}",
            record.sequence,
            record.storage_protocol,
            record.extraction_version,
            record.phase_raw,
            record.project_identity,
            record.checksum
        );
        std::fs::write(&slot.path, bytes).expect("rewrite the state slot");
        assert_eq!(classify(paths).status(), &ExtractionStatus::Current);
    }

    /// Runs `sql` on the database and closes it, which folds the write into
    /// the main file and removes the sidecars.
    fn alter_database(paths: &IndexPaths, sql: &str) {
        let conn = Connection::open(paths.current_db()).expect("open the database");
        conn.execute_batch(sql).expect("alter the database");
        conn.close().expect("close the database");
        assert_no_sidecars(&paths.current_db());
    }

    fn assert_no_sidecars(db: &Path) {
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = db.as_os_str().to_os_string();
            sidecar.push(suffix);
            assert!(!PathBuf::from(sidecar).exists(), "{suffix} beside {db:?}");
        }
    }

    fn exclusive(paths: &IndexPaths) -> IndexLease {
        IndexLease::acquire_exclusive_existing(paths, deadline(), || false)
            .expect("acquire the exclusive lease")
    }

    fn replaced(paths: &IndexPaths) -> Option<ReplacedReason> {
        match Store::open_for_read(paths, deadline(), || false) {
            Err(StoreError::StateRejected {
                status: ExtractionStatus::Replaced { reason },
            }) => Some(reason),
            Ok(_) => None,
            Err(error) => panic!("a read failed for another reason: {error}"),
        }
    }

    #[test]
    fn bindings_are_new_random_lowercase_hex() {
        let first = generate().expect("draw a binding");
        let second = generate().expect("draw another binding");
        assert!(is_well_formed(&first), "{first}");
        assert!(is_well_formed(&second), "{second}");
        assert_ne!(first, second, "two draws of 128 random bits collided");
        for malformed in [
            "",
            "00",
            &first.to_uppercase(),
            &format!("{first}0"),
            &"g".repeat(32),
        ] {
            assert!(!is_well_formed(malformed), "{malformed:?} is not a binding");
        }
    }

    /// The state slot a rebuild publishes names the binding its database
    /// records in the main file, and every rebuild draws a new one.
    #[test]
    fn a_rebuild_publishes_the_binding_its_database_records() {
        let (_project, paths) = indexed("rebuilt");
        let slot = authority(&paths);
        let published = slot
            .record
            .database_binding
            .clone()
            .expect("the published Current slot names a binding");
        assert!(is_well_formed(&published), "{published}");
        assert_eq!(
            recorded_binding(&paths).as_deref(),
            Some(published.as_str())
        );
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&slot.path).unwrap()).unwrap();
        assert_eq!(json["databaseBinding"], published.as_str());
        assert_no_sidecars(&paths.current_db());
        drop(Store::open_for_read(&paths, deadline(), || false).expect("the index is served"));

        rebuild(&paths, RebuildKind::Reindex);
        let again = authority(&paths).record.database_binding;
        assert!(again.is_some() && again != Some(published), "{again:?}");
        assert_eq!(recorded_binding(&paths), again);
    }

    /// `Current -> Current` is the binding entry's transition alone: an
    /// ordinary publication requesting it is an invalid transition, and the
    /// entry refuses every other state.
    #[test]
    fn current_over_current_is_published_only_by_the_binding_entry() {
        let (_project, paths) = indexed("entry");
        let before = authority(&paths).record;
        let lease = exclusive(&paths);
        let error = publish_index_state(&paths, &lease, StatePhase::Current)
            .expect_err("an ordinary publication must not succeed Current with Current");
        assert!(
            matches!(
                &error,
                StatePublishError::InvalidTransition {
                    current: ExtractionStatus::Current,
                    requested: StatePhase::Current,
                }
            ),
            "{error:?}"
        );
        assert_eq!(
            authority(&paths).record,
            before,
            "a refusal changed the slot"
        );

        let binding = generate().unwrap();
        let published = bind_current_index_state(&paths, &lease, &binding)
            .expect("the binding entry succeeds Current with Current");
        assert_eq!(published.record.sequence, before.sequence + 1);
        assert_eq!(published.record.phase, Some(StatePhase::Current));
        assert_eq!(
            published.record.database_binding.as_deref(),
            Some(binding.as_str())
        );
        assert_eq!(authority(&paths).record, published.record);
        drop(lease);

        let fresh = TempProject::new("entry-missing");
        let fresh_paths = fresh.paths();
        let lease = IndexLease::create_exclusive(&fresh_paths, deadline(), || false).unwrap();
        for expected in ["missing", "building"] {
            let error = bind_current_index_state(&fresh_paths, &lease, &binding)
                .expect_err("the binding entry succeeds only Current");
            assert!(
                matches!(
                    (&error, expected),
                    (
                        StatePublishError::InvalidTransition {
                            current: ExtractionStatus::Missing,
                            requested: StatePhase::Current,
                        },
                        "missing"
                    ) | (
                        StatePublishError::InvalidTransition {
                            current: ExtractionStatus::Building { .. },
                            requested: StatePhase::Current,
                        },
                        "building"
                    )
                ),
                "{expected}: {error:?}"
            );
            publish_index_state(&fresh_paths, &lease, StatePhase::Building).unwrap();
        }
    }

    /// A slot a release before bindings published is served, and only its
    /// first writable open binds it: a new binding in the database's main
    /// file and in the slot, one publication. Read-only opens write nothing.
    #[test]
    fn an_unbound_slot_is_served_and_bound_by_its_first_incremental_sync() {
        let (_project, paths) = indexed("unbound");
        let carried = authority(&paths).record.database_binding;
        rewrite_binding(&paths, "");
        let unbound = authority(&paths).record;
        assert_eq!(unbound.database_binding, None);

        let slots = slot_bytes(&paths);
        drop(
            Store::open_for_read(&paths, deadline(), || false).expect("an unbound slot is served"),
        );
        let status = Store::open_for_status(&paths, deadline(), || false).expect("status");
        assert_eq!(status.status, Some(ExtractionStatus::Current));
        assert!(status.store().is_some());
        drop(status);
        assert_eq!(
            slot_bytes(&paths),
            slots,
            "a read-only open wrote the state slots"
        );

        let opened = Store::open_for_write(
            &paths,
            exclusive(&paths),
            StoreWritePurpose::IncrementalSync,
        )
        .expect("open the unbound index for a sync");
        let StoreWriteOpen::Current(store) = opened else {
            panic!("an unbound Current index is synced in place: {opened:?}");
        };
        let bound = authority(&paths).record;
        assert_eq!(
            bound.sequence,
            unbound.sequence + 1,
            "one publication binds it"
        );
        assert_eq!(bound.phase, Some(StatePhase::Current));
        let binding = bound
            .database_binding
            .clone()
            .expect("the first sync binds the slot");
        assert!(is_well_formed(&binding), "{binding}");
        assert_ne!(
            Some(&binding),
            carried.as_ref(),
            "a new binding, not the database's old one"
        );
        assert_eq!(
            recorded_binding(&paths).as_deref(),
            Some(binding.as_str()),
            "the binding is in the main file before the slot names it"
        );
        store.finish_current_mutation().expect("finish the sync");
        drop(
            Store::open_for_read(&paths, deadline(), || false).expect("the bound index is served"),
        );

        let opened = Store::open_for_write(
            &paths,
            exclusive(&paths),
            StoreWritePurpose::IncrementalSync,
        )
        .expect("open the bound index for a sync");
        let StoreWriteOpen::Current(store) = opened else {
            panic!("a bound Current index is synced in place: {opened:?}");
        };
        store
            .finish_current_mutation()
            .expect("finish the second sync");
        assert_eq!(
            authority(&paths).record,
            bound,
            "a bound slot is not published again"
        );
    }

    /// Another namespace's database renamed over this one's, with this one's
    /// state slots kept, is `Replaced`: reads and status refuse it, only the
    /// lifecycle writers accept it, and the sync's rebuild binds a new one.
    #[test]
    fn a_database_from_another_namespace_is_replaced_and_rebuilt_by_a_sync() {
        let (_home, paths) = indexed("home");
        let (_other, other) = indexed("other");
        let staged = paths.current_db().with_file_name(".swap.tmp");
        std::fs::copy(other.current_db(), &staged).expect("stage the other database");
        std::fs::rename(&staged, paths.current_db()).expect("rename it over this one's");
        let slots = slot_bytes(&paths);

        let error = Store::open_for_read(&paths, deadline(), || false)
            .expect_err("a replaced database is not served");
        assert!(
            matches!(
                &error,
                StoreError::StateRejected {
                    status: ExtractionStatus::Replaced {
                        reason: ReplacedReason::BindingMismatch
                    }
                }
            ),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("replaced") && message.contains("codegraph sync"),
            "{message}"
        );
        let status = Store::open_for_status(&paths, deadline(), || false).expect("status");
        assert_eq!(
            status.status,
            Some(ExtractionStatus::Replaced {
                reason: ReplacedReason::BindingMismatch
            })
        );
        assert!(status.store().is_none(), "status keeps no store over it");
        drop(status);

        let replaced_status = ExtractionStatus::Replaced {
            reason: ReplacedReason::BindingMismatch,
        };
        for purpose in [
            StoreWritePurpose::CurrentMutation,
            StoreWritePurpose::StaleSidecarRecovery,
        ] {
            let error = Store::open_for_write(&paths, exclusive(&paths), purpose)
                .expect_err("only a lifecycle writer accepts a replaced database");
            assert!(
                matches!(&error, StoreError::WritePurposeRejected { purpose: refused, status }
                    if *refused == purpose && *status == replaced_status),
                "{purpose}: {error:?}"
            );
        }
        for purpose in [
            StoreWritePurpose::FullRebuild,
            StoreWritePurpose::UninitContinuation,
        ] {
            let opened = Store::open_for_write(&paths, exclusive(&paths), purpose).unwrap();
            let (StoreWriteOpen::FullRebuildRequired(authorization)
            | StoreWriteOpen::UninitContinuation(authorization)) = opened
            else {
                panic!("{purpose} authorizes a replaced database: {opened:?}");
            };
            assert_eq!(authorization.status(), &replaced_status, "{purpose}");
        }
        assert_eq!(
            slot_bytes(&paths),
            slots,
            "a refusal or an authorization wrote a slot"
        );

        let opened = Store::open_for_write(
            &paths,
            exclusive(&paths),
            StoreWritePurpose::IncrementalSync,
        )
        .expect("a sync opens a replaced database for a rebuild");
        let StoreWriteOpen::FullRebuildRequired(authorization) = opened else {
            panic!("a sync rebuilds a replaced database: {opened:?}");
        };
        assert_eq!(authorization.status(), &replaced_status);
        let rebuilt = resume_full_rebuild(&paths, authorization)
            .expect("the sync's rebuild accepts it")
            .open_store()
            .expect("open the rebuild target");
        rebuilt.finish().expect("finish the rebuild");
        let binding = authority(&paths).record.database_binding;
        assert!(binding.is_some(), "the rebuild binds the new database");
        assert_ne!(binding, authority(&other).record.database_binding);
        assert_eq!(recorded_binding(&paths), binding);
        assert_eq!(replaced(&paths), None, "the rebuilt index is served");
    }

    /// A `-wal` or `-shm` beside the database, as a process killed with it
    /// open leaves them, does not hide a database that records another
    /// binding than the slot names: reads and status report it as `Replaced`,
    /// which is what a starting daemon rebuilds, and leave the sidecars where
    /// they are; the rebuild removes them. A database whose binding or stamp
    /// is missing is refused for the sidecar instead, as the published
    /// database beside a sidecar is: a checkpoint another connection held
    /// back can leave the published database's last rows in the log.
    #[test]
    fn a_replaced_database_beside_a_sidecar_is_still_replaced() {
        let sidecar = |paths: &IndexPaths, suffix: &str| {
            let mut path = paths.current_db().into_os_string();
            path.push(suffix);
            PathBuf::from(path)
        };
        let leave_sidecars = |paths: &IndexPaths| {
            std::fs::write(sidecar(paths, "-wal"), b"").expect("leave a -wal");
            std::fs::write(sidecar(paths, "-shm"), b"").expect("leave a -shm");
        };
        let refused_for_the_sidecar = |paths: &IndexPaths, what: &str| {
            let error = Store::open_for_read(paths, deadline(), || false)
                .expect_err("a database beside a sidecar is not served");
            assert!(
                matches!(&error, StoreError::CurrentWithDatabaseSidecar { .. }),
                "{what}: {error:?}"
            );
        };
        let (_home, paths) = indexed("sidecar-home");
        let (_other, other) = indexed("sidecar-other");
        leave_sidecars(&paths);
        refused_for_the_sidecar(&paths, "the published database");

        let staged = paths.current_db().with_file_name(".swap.tmp");
        std::fs::copy(other.current_db(), &staged).expect("stage the other database");
        std::fs::rename(&staged, paths.current_db()).expect("rename it over this one's");
        assert_eq!(replaced(&paths), Some(ReplacedReason::BindingMismatch));
        let status = Store::open_for_status(&paths, deadline(), || false).expect("status");
        assert_eq!(
            status.status,
            Some(ExtractionStatus::Replaced {
                reason: ReplacedReason::BindingMismatch
            })
        );
        drop(status);
        assert!(
            sidecar(&paths, "-wal").exists() && sidecar(&paths, "-shm").exists(),
            "a gate removed a sidecar"
        );
        rebuild(&paths, RebuildKind::Reindex);
        assert_no_sidecars(&paths.current_db());
        assert_eq!(replaced(&paths), None, "the rebuilt index is served");
        assert_ne!(
            authority(&paths).record.database_binding,
            authority(&other).record.database_binding
        );

        let (_project, lost_binding) = indexed("sidecar-lost-binding");
        alter_database(
            &lost_binding,
            &format!("DELETE FROM project_metadata WHERE key = '{NAMESPACE_BINDING_KEY}';"),
        );
        leave_sidecars(&lost_binding);
        refused_for_the_sidecar(&lost_binding, "a database without its binding");

        let (_project, lost_stamp) = indexed("sidecar-lost-stamp");
        alter_database(
            &lost_stamp,
            &format!("DELETE FROM project_metadata WHERE key = '{EXTRACTION_VERSION_KEY}';"),
        );
        leave_sidecars(&lost_stamp);
        refused_for_the_sidecar(&lost_stamp, "a database without its stamp");
    }

    /// A database without the binding its bound slot names, one without its
    /// extraction stamp (bound slot or not), and a slot naming a binding of
    /// the wrong JSON type are all `Replaced`; `uninit --force` discards such
    /// an index as it discards a Current one.
    #[test]
    fn a_database_that_lost_its_binding_or_stamp_is_replaced() {
        let (_project, paths) = indexed("lost-binding");
        alter_database(
            &paths,
            &format!("DELETE FROM project_metadata WHERE key = '{NAMESPACE_BINDING_KEY}';"),
        );
        assert_eq!(replaced(&paths), Some(ReplacedReason::BindingMissing));

        let (_project, paths) = indexed("lost-stamp");
        alter_database(
            &paths,
            &format!("DELETE FROM project_metadata WHERE key = '{EXTRACTION_VERSION_KEY}';"),
        );
        assert_eq!(replaced(&paths), Some(ReplacedReason::StampMissing));
        rewrite_binding(&paths, "");
        assert_eq!(
            replaced(&paths),
            Some(ReplacedReason::StampMissing),
            "an unbound slot's database without its stamp is replaced too"
        );
        uninit_index(&paths, deadline(), || false).expect("uninit discards a replaced index");
        assert!(!paths.current_db().exists());

        let (_project, paths) = indexed("typed-binding");
        rewrite_binding(&paths, ",\"databaseBinding\":7");
        assert_eq!(
            authority(&paths).record.database_binding.as_deref(),
            Some("7")
        );
        assert_eq!(replaced(&paths), Some(ReplacedReason::BindingMismatch));
        rewrite_binding(&paths, ",\"databaseBinding\":null");
        assert_eq!(authority(&paths).record.database_binding, None);
        assert_eq!(replaced(&paths), None, "a null binding is an unbound slot");
    }

    /// Writes another tool's SQLite database, one table of its own and no
    /// `project_metadata`, over the index's database file in place.
    fn overwrite_with_another_database(paths: &IndexPaths) {
        let other = paths.project().join("other.db");
        let conn = Connection::open(&other).expect("create the other database");
        conn.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
            .expect("fill the other database");
        conn.close().expect("close the other database");
        std::fs::copy(&other, paths.current_db()).expect("write it over the index's database");
        std::fs::remove_file(&other).expect("remove the other database");
        assert_no_sidecars(&paths.current_db());
    }

    /// A database without `project_metadata`, the table that holds the stamp
    /// and the binding, records neither, so it is `Replaced` as a database
    /// without those rows is: `BindingMissing` under a bound slot and
    /// `StampMissing` under an unbound one, whether the table was dropped or
    /// another tool's database took the file's place. A sync and a reindex
    /// rebuild it, and `uninit --force` discards it.
    #[test]
    fn a_database_without_its_metadata_table_is_replaced() {
        let (_project, paths) = indexed("dropped-table");
        alter_database(&paths, "DROP TABLE project_metadata;");
        assert_eq!(replaced(&paths), Some(ReplacedReason::BindingMissing));
        let status = Store::open_for_status(&paths, deadline(), || false).expect("status");
        assert_eq!(
            status.status,
            Some(ExtractionStatus::Replaced {
                reason: ReplacedReason::BindingMissing
            })
        );
        drop(status);
        rewrite_binding(&paths, "");
        assert_eq!(
            replaced(&paths),
            Some(ReplacedReason::StampMissing),
            "the database an unbound slot names has no stamp without the table"
        );
        let opened = Store::open_for_write(
            &paths,
            exclusive(&paths),
            StoreWritePurpose::IncrementalSync,
        )
        .expect("a sync opens it for a rebuild");
        let StoreWriteOpen::FullRebuildRequired(authorization) = opened else {
            panic!("a sync rebuilds it: {opened:?}");
        };
        resume_full_rebuild(&paths, authorization)
            .expect("the sync's rebuild accepts it")
            .open_store()
            .expect("open the rebuild target")
            .finish()
            .expect("finish the rebuild");
        assert_eq!(replaced(&paths), None, "the rebuilt index is served");

        let (_project, paths) = indexed("other-tool");
        overwrite_with_another_database(&paths);
        assert_eq!(replaced(&paths), Some(ReplacedReason::BindingMissing));
        rebuild(&paths, RebuildKind::Reindex);
        assert_eq!(replaced(&paths), None, "the reindexed index is served");
        overwrite_with_another_database(&paths);
        rewrite_binding(&paths, "");
        assert_eq!(replaced(&paths), Some(ReplacedReason::StampMissing));
        uninit_index(&paths, deadline(), || false).expect("uninit discards it");
        assert!(!paths.current_db().exists());
    }

    /// Only a missing table reads as missing rows. A `project_metadata` the
    /// read fails on, here one without a `value` column, fails the open with
    /// the read's error, bound slot or not: the database is not called
    /// replaced, and nothing serves it.
    #[test]
    fn a_metadata_table_the_read_fails_on_is_an_error() {
        let (_project, paths) = indexed("unreadable-table");
        alter_database(
            &paths,
            "DROP TABLE project_metadata; CREATE TABLE project_metadata (key TEXT PRIMARY KEY);",
        );
        let error = Store::open_for_read(&paths, deadline(), || false)
            .expect_err("a database whose binding cannot be read is not served");
        assert!(
            matches!(error, StoreError::ReadNamespaceBinding { .. }),
            "{error:?}"
        );
        let error = Store::open_for_status(&paths, deadline(), || false)
            .expect_err("status fails closed on it too");
        assert!(
            matches!(error, StoreError::ReadNamespaceBinding { .. }),
            "{error:?}"
        );
        rewrite_binding(&paths, "");
        let error = Store::open_for_read(&paths, deadline(), || false)
            .expect_err("a database whose stamp cannot be read is not served");
        assert!(
            matches!(error, StoreError::ReadExtractionStamp { .. }),
            "{error:?}"
        );
    }

    /// A database whose schema cannot be read, here because the b-tree header
    /// of its first page, which holds the schema, names no page type, is not
    /// taken for one without the metadata table: the open fails with the
    /// read's error, bound slot or not.
    #[test]
    fn a_database_whose_schema_cannot_be_read_is_an_error() {
        let (_project, paths) = indexed("damaged-schema");
        let mut bytes = std::fs::read(paths.current_db()).expect("read the database");
        bytes[100] = 0xff;
        std::fs::write(paths.current_db(), bytes).expect("damage the first page");
        let error = Store::open_for_read(&paths, deadline(), || false)
            .expect_err("a database whose schema cannot be read is not served");
        assert!(
            matches!(error, StoreError::ReadNamespaceBinding { .. }),
            "{error:?}"
        );
        rewrite_binding(&paths, "");
        let error = Store::open_for_read(&paths, deadline(), || false)
            .expect_err("a database whose schema cannot be read is not served");
        assert!(
            matches!(error, StoreError::ReadExtractionStamp { .. }),
            "{error:?}"
        );
    }

    /// Writes slot `index` as a valid `Current` at `sequence` that names no
    /// binding, as a release before bindings wrote one.
    fn write_unbound_current(paths: &IndexPaths, index: usize, sequence: u64) {
        write_current_slot(paths, index, sequence, CURRENT_EXTRACTION_VERSION, "");
    }

    /// Writes slot `index` as a valid `Current` at `sequence` and
    /// `extraction_version`, with `extra` after the six canonical fields.
    fn write_current_slot(
        paths: &IndexPaths,
        index: usize,
        sequence: u64,
        extraction_version: u64,
        extra: &str,
    ) {
        let identity = paths.project_identity();
        let checksum = checksum_hex(
            sequence,
            CURRENT_STORAGE_PROTOCOL,
            extraction_version,
            "current",
            identity,
        );
        let bytes = format!(
            "{{\"sequence\":{sequence},\"storageProtocol\":{CURRENT_STORAGE_PROTOCOL},\
             \"extractionVersion\":{extraction_version},\"phase\":\"current\",\
             \"projectIdentity\":\"{identity}\",\"checksum\":\"{checksum}\"{extra}}}"
        );
        std::fs::write(&paths.state_slots()[index], bytes).expect("write the state slot");
    }

    /// The slots holding a valid `Current` that names no binding: each would
    /// serve any database without a comparison once it is the only slot.
    fn unbound_current_slots(paths: &IndexPaths) -> Vec<usize> {
        let classification = classify(paths);
        (0..2)
            .filter(|&index| {
                matches!(
                    classification.slot(index),
                    SlotOutcome::Valid(record)
                        if record.phase == Some(StatePhase::Current)
                            && record.database_binding.is_none()
                )
            })
            .collect()
    }

    /// One incremental sync that changes no row.
    fn sync_in_place(paths: &IndexPaths) {
        let opened =
            Store::open_for_write(paths, exclusive(paths), StoreWritePurpose::IncrementalSync)
                .expect("open the index for a sync");
        let StoreWriteOpen::Current(store) = opened else {
            panic!("a Current index is synced in place: {opened:?}");
        };
        store.finish_current_mutation().expect("finish the sync");
    }

    /// Renames a copy of `other`'s database over `paths`' own, removes
    /// `paths`' authoritative slot, and reports how the opens served the
    /// database no remaining slot published: a read and a status probe must
    /// refuse it, and a sync must not open it as the index.
    fn served_after_swap(paths: &IndexPaths, other: &IndexPaths) -> Vec<String> {
        let staged = paths.current_db().with_file_name(".swap.tmp");
        std::fs::copy(other.current_db(), &staged).expect("stage the other database");
        std::fs::rename(&staged, paths.current_db()).expect("rename it over this one's");
        std::fs::remove_file(authority(paths).path).expect("remove the authoritative slot");

        let mut served = Vec::new();
        match Store::open_for_read(paths, deadline(), || false) {
            Err(
                StoreError::MissingStateWithDatabase { .. }
                | StoreError::StateRejected {
                    status: ExtractionStatus::Replaced { .. },
                },
            ) => {}
            Ok(_) => served.push("a read served it".to_string()),
            Err(error) => served.push(format!("a read failed for another reason: {error}")),
        }
        if let Ok(status) = Store::open_for_status(paths, deadline(), || false)
            && status.store().is_some()
        {
            served.push(format!("status reports it as {:?}", status.status));
        }
        if let Ok(StoreWriteOpen::Current(_)) =
            Store::open_for_write(paths, exclusive(paths), StoreWritePurpose::IncrementalSync)
        {
            served.push("a sync opened it as the index".to_string());
        }
        served
    }

    /// The first sync binds a slot a release before bindings published and
    /// leaves no unbound `Current` slot beside the bound one, which would
    /// serve a database swapped in after the sync once the bound slot is
    /// removed.
    #[test]
    fn the_first_sync_leaves_no_unbound_slot_to_fall_back_on() {
        let (_home, paths) = indexed("fallback");
        let (_other, other) = indexed("fallback-other");
        // A release before bindings: a building slot and an unbound current.
        rewrite_binding(&paths, "");
        assert_eq!(
            unbound_current_slots(&paths),
            [usize::from(authority(&paths).index)]
        );

        sync_in_place(&paths);
        assert!(
            authority(&paths).record.database_binding.is_some(),
            "the first sync binds the slot"
        );
        let mut problems = Vec::new();
        let left = unbound_current_slots(&paths);
        if !left.is_empty() {
            problems.push(format!("the sync left an unbound Current in slot {left:?}"));
        }
        problems.extend(served_after_swap(&paths, &other));
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// A crash after the binding publication, before the unbound slot it
    /// succeeded is dealt with, leaves both slots `Current`. The next sync
    /// finishes the binding, so no unbound slot is left to serve a database
    /// swapped in after it.
    #[test]
    fn a_sync_finishes_a_binding_a_crash_cut_short() {
        let (_home, paths) = indexed("crash");
        let (_other, other) = indexed("crash-other");
        let bound = authority(&paths);
        assert!(bound.record.database_binding.is_some());
        let inactive = 1 - usize::from(bound.index);
        let older = bound.record.sequence.checked_sub(1).expect("an older slot");
        write_unbound_current(&paths, inactive, older);
        assert_eq!(
            authority(&paths),
            bound,
            "the bound slot stays authoritative"
        );
        assert_eq!(unbound_current_slots(&paths), [inactive]);

        sync_in_place(&paths);
        let mut problems = Vec::new();
        let left = unbound_current_slots(&paths);
        if !left.is_empty() {
            problems.push(format!("the sync left an unbound Current in slot {left:?}"));
        }
        problems.extend(served_after_swap(&paths, &other));
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// A sync over a bound slot removes no other slot beside it: not the
    /// building slot every rebuild leaves, not a `Current` an older extraction
    /// version wrote, and not a `Current` naming another binding. Were any of
    /// them authoritative, it would be refused or compared, not served as is.
    #[test]
    fn a_sync_keeps_every_other_slot_beside_a_bound_one() {
        let elsewhere = format!(
            ",\"databaseBinding\":\"{}\"",
            generate().expect("draw a binding")
        );
        let older = CURRENT_EXTRACTION_VERSION - 1;
        for (case, beside) in [
            ("building", None),
            ("older", Some((older, String::new()))),
            ("elsewhere", Some((CURRENT_EXTRACTION_VERSION, elsewhere))),
        ] {
            let (_project, paths) = indexed(&format!("kept-{case}"));
            let bound = authority(&paths);
            let inactive = 1 - usize::from(bound.index);
            if let Some((extraction_version, extra)) = beside {
                let sequence = bound.record.sequence.checked_sub(1).expect("an older slot");
                write_current_slot(&paths, inactive, sequence, extraction_version, &extra);
                assert_eq!(authority(&paths), bound, "{case}: the bound slot stays");
                assert_eq!(classify(&paths).status(), &ExtractionStatus::Current);
            }
            assert!(
                matches!(classify(&paths).slot(inactive), SlotOutcome::Valid(_)),
                "{case}: a valid slot sits beside the bound one"
            );
            let slots = slot_bytes(&paths);
            sync_in_place(&paths);
            assert_eq!(slot_bytes(&paths), slots, "{case}: the sync changed a slot");
        }
    }

    /// A database the namespace did not publish that a newer codegraph wrote
    /// is refused as the newer codegraph's, not as `Replaced`: the rebuild
    /// that replaces a replaced database refuses it (OD-19), so a sync would
    /// not recover it. A read, `status` and a sync give that refusal, which
    /// offers `uninit --force`, under a bound slot and under an unbound one
    /// whose database lost its stamp, and change nothing; `uninit --force`
    /// then discards it, as it discards any replaced database.
    #[test]
    fn a_replaced_database_a_newer_codegraph_wrote_is_refused_as_newer() {
        let newer = crate::migrations::CURRENT_SCHEMA_VERSION + 1;
        let (_home, paths) = indexed("newer-home");
        let (_other, other) = indexed("newer-other");
        alter_database(
            &other,
            &format!(
                "INSERT INTO schema_versions (version, applied_at, description) \
                 VALUES ({newer}, 0, 'newer');"
            ),
        );
        let staged = paths.current_db().with_file_name(".swap.tmp");
        std::fs::copy(other.current_db(), &staged).expect("stage the other database");
        std::fs::rename(&staged, paths.current_db()).expect("rename it over this one's");
        let bytes = || (std::fs::read(paths.current_db()).ok(), slot_bytes(&paths));

        for case in ["bound", "unbound, without its stamp"] {
            if case != "bound" {
                alter_database(
                    &paths,
                    &format!(
                        "DELETE FROM project_metadata WHERE key = '{EXTRACTION_VERSION_KEY}';"
                    ),
                );
                rewrite_binding(&paths, "");
            }
            let before = bytes();
            let refused_as_newer = |what: &str, error: StoreError| {
                assert!(
                    matches!(
                        error,
                        StoreError::FutureSchema { found, discard_with_uninit: true, .. }
                            if found == newer
                    ),
                    "{case}: {what}: {error:?}"
                );
            };
            refused_as_newer(
                "a read",
                Store::open_for_read(&paths, deadline(), || false)
                    .expect_err("a newer codegraph's database is not served"),
            );
            match Store::open_for_status(&paths, deadline(), || false) {
                Err(error) => refused_as_newer("status", error),
                Ok(status) => panic!("{case}: status reports {:?}", status.status),
            }
            refused_as_newer(
                "a sync",
                Store::open_for_write(
                    &paths,
                    exclusive(&paths),
                    StoreWritePurpose::IncrementalSync,
                )
                .expect_err("a sync does not rebuild a newer codegraph's database"),
            );
            assert!(bytes() == before, "{case}: a refusal changed the index");
        }
        uninit_index(&paths, deadline(), || false).expect("uninit discards it");
        assert!(!paths.current_db().exists());
    }
}
