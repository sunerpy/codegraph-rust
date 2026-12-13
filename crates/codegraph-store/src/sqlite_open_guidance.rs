//! What to check when SQLite cannot open or read an index database (upstream
//! #2796).
//!
//! The error itself already says what SQLite reported and for which file. A
//! user then still has to work out what a bare "unable to open database file"
//! or "file is not a database" asks of them, so the error is followed by
//! SQLite's name for the code and one sentence for the usual cause. The
//! recovery named for a database SQLite cannot read is the one that works on
//! such a namespace: no CodeGraph command replaces a current database it
//! cannot read, so it is removing the database files and both index-state
//! slots and running `codegraph init`. The index directory stays, and with it
//! the user's `config.toml` and `codegraph.json`. An I/O failure on an index
//! Windows and WSL share keeps its own guidance
//! ([`crate::wsl_shared_index_guidance`]).

use std::error::Error;
use std::path::Path;

use codegraph_core::IndexPaths;
use codegraph_core::index_paths::DEFAULT_CURRENT_DIR;
use rusqlite::ffi;

use crate::connection::database_sidecar_path;
use crate::{RebuildError, SchemaVersionReadError, StoreError, UninitError};

/// Guidance for `error` when SQLite reported one of the result codes an index
/// open meets in practice; `None` for any other error, and when the Windows
/// and WSL guidance applies instead. The text ends with a newline.
pub fn sqlite_open_guidance(error: &(dyn Error + 'static)) -> Option<String> {
    guidance_for(error, codegraph_core::wsl::is_wsl_windows_drive)
}

/// Whether the guidance for `error` names files to remove: those of a
/// database SQLite cannot read (`SQLITE_CORRUPT`, `SQLITE_NOTADB`). An agent
/// that reads the guidance leaves that removal to the user.
pub fn sqlite_open_guidance_removes_files(error: &(dyn Error + 'static)) -> bool {
    removes_files(error, codegraph_core::wsl::is_wsl_windows_drive)
}

fn removes_files(
    error: &(dyn Error + 'static),
    on_wsl_windows_drive: impl Fn(&Path) -> bool,
) -> bool {
    matches!(
        failure_of(error, on_wsl_windows_drive),
        Some((_, ffi::SQLITE_CORRUPT | ffi::SQLITE_NOTADB))
    )
}

/// The recovery of a namespace whose index state is current while its
/// database is gone or unreadable: no CodeGraph command can rebuild it in
/// place, so the user removes the database, its two SQLite sidecars and both
/// index-state slots under `index_dir`, and initializes `project` again. The
/// index directory and everything else in it stay, such as the user's
/// `config.toml` and `codegraph.json`, and on a WSL Windows drive the
/// `.codegraph-wsl` directory that keeps the index apart from Windows'. An
/// index directory other than [`DEFAULT_CURRENT_DIR`] is named to `init` as
/// `CODEGRAPH_DIR`, so the command rebuilds the same directory wherever it
/// runs.
pub fn damaged_namespace_recovery(index_dir: &Path, project: &Path) -> String {
    let db = IndexPaths::database_in(index_dir);
    let [slot0, slot1] = IndexPaths::state_slots_in(index_dir);
    let files = [
        database_sidecar_path(&db, "-wal"),
        database_sidecar_path(&db, "-shm"),
        slot0,
        slot1,
    ];
    let files = std::iter::once(&db)
        .chain(&files)
        .map(|file| format!("\"{}\"", file.display()))
        .collect::<Vec<_>>()
        .join(" ");
    let init_env = match index_dir.file_name() {
        Some(name) if name != DEFAULT_CURRENT_DIR => {
            format!("CODEGRAPH_DIR=\"{}\" ", Path::new(name).display())
        }
        _ => String::new(),
    };
    format!(
        "no CodeGraph CLI command can recover this externally damaged namespace. After confirming no CodeGraph process is using it, run `rm -f -- {files} && {init_env}codegraph init \"{}\"`.",
        project.display()
    )
}

/// The database and SQLite's primary result code of the first SQLite
/// failure on `error`'s source chain, unless the Windows and WSL guidance
/// applies.
fn failure_of<'a>(
    error: &'a (dyn Error + 'static),
    on_wsl_windows_drive: impl Fn(&Path) -> bool,
) -> Option<(&'a Path, i32)> {
    if crate::wsl_shared_index::guidance_for(error, &on_wsl_windows_drive).is_some() {
        return None;
    }
    let mut cause = Some(error);
    std::iter::from_fn(|| {
        let current = cause?;
        cause = current.source();
        Some(current)
    })
    .find_map(|error| sqlite_failure(store_error_of(error)?))
}

fn guidance_for(
    error: &(dyn Error + 'static),
    on_wsl_windows_drive: impl Fn(&Path) -> bool,
) -> Option<String> {
    let (db, code) = failure_of(error, on_wsl_windows_drive)?;
    let (name, hint) = match code {
        ffi::SQLITE_BUSY => (
            "SQLITE_BUSY",
            "Another process has the database locked; retry when it is done.".to_string(),
        ),
        ffi::SQLITE_PERM => (
            "SQLITE_PERM",
            "Check that you can read and write the database file and its folder.".to_string(),
        ),
        ffi::SQLITE_READONLY => (
            "SQLITE_READONLY",
            "The database or its folder is read-only, and CodeGraph has to write its index there."
                .to_string(),
        ),
        ffi::SQLITE_IOERR => (
            "SQLITE_IOERR",
            "SQLite could not read or write the file. On a network share, or another filesystem \
             without reliable file locking, keep the project and its index on a local disk."
                .to_string(),
        ),
        ffi::SQLITE_CORRUPT => (
            "SQLITE_CORRUPT",
            format!("The database is damaged; {}", damaged_recovery(db)?),
        ),
        ffi::SQLITE_FULL => (
            "SQLITE_FULL",
            "The disk is full; free some space, then retry.".to_string(),
        ),
        ffi::SQLITE_CANTOPEN => (
            "SQLITE_CANTOPEN",
            "Check that the folder exists and that you can read and write it, and that no other \
             program (a backup or antivirus scan, say) holds the file open."
                .to_string(),
        ),
        ffi::SQLITE_NOTADB => (
            "SQLITE_NOTADB",
            format!(
                "The file is not a SQLite database; {}",
                damaged_recovery(db)?
            ),
        ),
        _ => return None,
    };
    Some(format!("{name}: {hint}\n"))
}

/// [`damaged_namespace_recovery`] for the index database at `db`: an index
/// directory is always one directory of its project (`IndexPaths`), and the
/// database sits in it.
fn damaged_recovery(db: &Path) -> Option<String> {
    let index_dir = db.parent()?;
    Some(damaged_namespace_recovery(index_dir, index_dir.parent()?))
}

/// The Store error `error` is or wraps. [`RebuildError::Store`] and
/// [`UninitError::Store`] wrap one transparently: their `source()` is the
/// Store error's own source, so a walk down the source chain never meets the
/// Store error itself. The Windows and WSL guidance reads errors the same way.
pub(crate) fn store_error_of<'a>(error: &'a (dyn Error + 'static)) -> Option<&'a StoreError> {
    if let Some(store) = error.downcast_ref::<StoreError>() {
        return Some(store);
    }
    if let Some(RebuildError::Store(store)) = error.downcast_ref::<RebuildError>() {
        return Some(store);
    }
    match error.downcast_ref::<UninitError>() {
        Some(UninitError::Store(store)) => Some(store),
        _ => None,
    }
}

/// The database and SQLite's primary result code of `error`, if SQLite
/// reported a failure. An extended code keeps the primary one in its low
/// byte.
fn sqlite_failure(error: &StoreError) -> Option<(&Path, i32)> {
    let (path, source) = match error {
        StoreError::Open { path, source }
        | StoreError::Configure { path, source }
        | StoreError::Migrate { path, source }
        | StoreError::ReadExtractionStamp { path, source }
        | StoreError::ReadNamespaceBinding { path, source }
        | StoreError::StampNamespaceBinding { path, source }
        | StoreError::Close { path, source }
        | StoreError::CheckpointWal { path, source }
        | StoreError::StampExtractionVersion { path, source } => (path, source),
        StoreError::ReadSchemaVersion {
            path,
            source: SchemaVersionReadError::Sqlite(source),
        } => (path, source),
        _ => return None,
    };
    match source {
        rusqlite::Error::SqliteFailure(failure, _) => {
            Some((path.as_path(), failure.extended_code & 0xff))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const DB: &str = "/home/user/repo/.codegraph/codegraph.db";
    const INDEX_DIR: &str = "/home/user/repo/.codegraph";

    /// The recovery the hint names for [`DB`]: remove the database, its two
    /// SQLite sidecars and both index-state slots, keep the index directory
    /// and everything else in it, then initialize the project again.
    fn db_recovery() -> String {
        let dir = Path::new(INDEX_DIR);
        let files = [
            dir.join("codegraph.db"),
            dir.join("codegraph.db-wal"),
            dir.join("codegraph.db-shm"),
            dir.join("index-state.0.json"),
            dir.join("index-state.1.json"),
        ]
        .iter()
        .map(|file| format!("\"{}\"", file.display()))
        .collect::<Vec<_>>()
        .join(" ");
        format!(
            "no CodeGraph CLI command can recover this externally damaged namespace. After confirming no CodeGraph process is using it, run `rm -f -- {files} && codegraph init \"/home/user/repo\"`."
        )
    }

    fn open_error(path: &str, extended_code: i32) -> StoreError {
        StoreError::Open {
            path: PathBuf::from(path),
            source: rusqlite::Error::SqliteFailure(ffi::Error::new(extended_code), None),
        }
    }

    fn off_wsl(error: &StoreError) -> Option<String> {
        guidance_for(error, |_| false)
    }

    #[test]
    fn each_code_an_open_meets_names_itself_and_what_to_check() {
        let recovery = db_recovery();
        let cases: [(i32, String); 8] = [
            (
                5,
                "SQLITE_BUSY: Another process has the database locked; retry when it is done.\n"
                    .to_string(),
            ),
            (
                3,
                "SQLITE_PERM: Check that you can read and write the database file and its folder.\n"
                    .to_string(),
            ),
            (
                8,
                "SQLITE_READONLY: The database or its folder is read-only, and CodeGraph has to write its index there.\n"
                    .to_string(),
            ),
            (
                10,
                "SQLITE_IOERR: SQLite could not read or write the file. On a network share, or another filesystem without reliable file locking, keep the project and its index on a local disk.\n"
                    .to_string(),
            ),
            (
                11,
                format!("SQLITE_CORRUPT: The database is damaged; {recovery}\n"),
            ),
            (
                13,
                "SQLITE_FULL: The disk is full; free some space, then retry.\n".to_string(),
            ),
            (
                14,
                "SQLITE_CANTOPEN: Check that the folder exists and that you can read and write it, and that no other program (a backup or antivirus scan, say) holds the file open.\n"
                    .to_string(),
            ),
            (
                26,
                format!("SQLITE_NOTADB: The file is not a SQLite database; {recovery}\n"),
            ),
        ];
        for (code, expected) in cases {
            assert_eq!(
                off_wsl(&open_error(DB, code)).as_deref(),
                Some(expected.as_str()),
                "code {code}"
            );
        }
    }

    #[test]
    fn an_extended_code_is_named_by_its_primary_code() {
        // SQLITE_BUSY_SNAPSHOT, SQLITE_CANTOPEN_ISDIR, SQLITE_IOERR_SHMMAP.
        for (extended, name) in [
            (517, "SQLITE_BUSY: "),
            (526, "SQLITE_CANTOPEN: "),
            (5130, "SQLITE_IOERR: "),
        ] {
            let guidance = off_wsl(&open_error(DB, extended)).expect("guidance");
            assert!(guidance.starts_with(name), "{extended}: {guidance}");
        }
    }

    #[test]
    fn the_hint_follows_the_error_wherever_it_is_in_the_chain() {
        let binding = StoreError::ReadNamespaceBinding {
            path: PathBuf::from(DB),
            source: rusqlite::Error::SqliteFailure(ffi::Error::new(26), None),
        };
        let wrapped = anyhow::Error::new(binding).context("opening the project");
        let guidance = guidance_for(wrapped.as_ref(), |_| false).expect("guidance");
        assert!(guidance.starts_with("SQLITE_NOTADB: "), "{guidance}");

        let schema = StoreError::ReadSchemaVersion {
            path: PathBuf::from(DB),
            source: SchemaVersionReadError::Sqlite(rusqlite::Error::SqliteFailure(
                ffi::Error::new(11),
                None,
            )),
        };
        let guidance = off_wsl(&schema).expect("guidance");
        assert!(guidance.starts_with("SQLITE_CORRUPT: "), "{guidance}");
    }

    #[test]
    fn other_errors_get_no_hint() {
        // SQLITE_ERROR and SQLITE_LOCKED have no hint.
        assert_eq!(off_wsl(&open_error(DB, 1)), None);
        assert_eq!(off_wsl(&open_error(DB, 6)), None);
        // Not SQLite's failure, and not a Store error at all.
        let no_rows = StoreError::ReadExtractionStamp {
            path: PathBuf::from(DB),
            source: rusqlite::Error::QueryReturnedNoRows,
        };
        assert_eq!(off_wsl(&no_rows), None);
        let io = StoreError::InspectArtifact {
            path: PathBuf::from(DB),
            source: std::io::Error::other("short read"),
        };
        assert_eq!(off_wsl(&io), None);
        let plain = std::io::Error::other("unrelated");
        assert_eq!(guidance_for(&plain, |_| false), None);
    }

    #[test]
    fn the_hint_sees_through_the_rebuild_and_uninit_errors_that_wrap_a_store_error() {
        // Both wrap a Store error transparently: their `source()` is the
        // Store error's own source, so the Store error never shows up on the
        // chain.
        let damaged = || StoreError::ReadNamespaceBinding {
            path: PathBuf::from(DB),
            source: rusqlite::Error::SqliteFailure(ffi::Error::new(11), None),
        };
        let rebuild = anyhow::Error::new(crate::RebuildError::Store(damaged()));
        let guidance = guidance_for(rebuild.as_ref(), |_| false).expect("rebuild guidance");
        assert!(guidance.starts_with("SQLITE_CORRUPT: "), "{guidance}");
        let rebuild =
            anyhow::Error::new(crate::RebuildError::Store(StoreError::ReadSchemaVersion {
                path: PathBuf::from(DB),
                source: SchemaVersionReadError::Sqlite(rusqlite::Error::SqliteFailure(
                    ffi::Error::new(11),
                    None,
                )),
            }))
            .context("rebuilding the index");
        let guidance = guidance_for(rebuild.as_ref(), |_| false).expect("rebuild guidance");
        assert!(guidance.starts_with("SQLITE_CORRUPT: "), "{guidance}");

        let uninit = anyhow::Error::new(crate::UninitError::Store(damaged()));
        let guidance = guidance_for(uninit.as_ref(), |_| false).expect("uninit guidance");
        assert!(guidance.starts_with("SQLITE_CORRUPT: "), "{guidance}");
        let uninit = anyhow::Error::new(crate::UninitError::Store(open_error(DB, 26)))
            .context("removing the index");
        let guidance = guidance_for(uninit.as_ref(), |_| false).expect("uninit guidance");
        assert!(guidance.starts_with("SQLITE_NOTADB: "), "{guidance}");

        // Their other variants carry no Store error.
        let refused = anyhow::Error::new(crate::UninitError::StateRejected {
            status: crate::ExtractionStatus::Missing,
        });
        assert_eq!(guidance_for(refused.as_ref(), |_| false), None);
    }

    #[test]
    fn the_recovery_removes_the_files_index_paths_names_and_keeps_the_rest() {
        let project = std::env::temp_dir().join(format!(
            "cg-sqlite-open-guidance-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&project).unwrap();
        let paths = codegraph_core::IndexPaths::resolve(&project, None).expect("index paths");
        let recovery = damaged_namespace_recovery(paths.current_root(), paths.project());
        let _ = std::fs::remove_dir_all(&project);

        let db = paths.current_db();
        let [slot0, slot1] = paths.state_slots();
        let files = [
            db.clone(),
            PathBuf::from(format!("{}-wal", db.display())),
            PathBuf::from(format!("{}-shm", db.display())),
            slot0,
            slot1,
        ]
        .iter()
        .map(|file| format!("\"{}\"", file.display()))
        .collect::<Vec<_>>()
        .join(" ");
        let command = format!(
            "rm -f -- {files} && codegraph init \"{}\"",
            paths.project().display()
        );
        assert!(
            recovery.contains(&format!("run `{command}`.")),
            "{recovery}\nexpected the command {command}"
        );
        // Not the index directory itself: its configuration stays.
        assert!(!recovery.contains("rm -rf"), "{recovery}");
        for kept in [paths.config_toml(), paths.extension_config()] {
            assert!(
                !recovery.contains(&kept.display().to_string()),
                "{recovery} names {}",
                kept.display()
            );
        }
    }

    #[test]
    fn the_recovery_names_an_index_directory_that_is_not_the_default_for_init() {
        // A directory `CODEGRAPH_DIR` names, and WSL's own on a Windows
        // drive: `codegraph init` builds the index there only with the name.
        for name in [".cgx", ".codegraph-wsl"] {
            let index_dir = Path::new("/home/user/repo").join(name);
            let recovery = damaged_namespace_recovery(&index_dir, Path::new("/home/user/repo"));
            let db = index_dir.join("codegraph.db");
            assert!(
                recovery.contains(&format!("rm -f -- \"{}\" ", db.display())),
                "{name}: {recovery}"
            );
            assert!(
                recovery.ends_with(&format!(
                    " && CODEGRAPH_DIR=\"{name}\" codegraph init \"/home/user/repo\"`."
                )),
                "{name}: {recovery}"
            );
        }
        // The default directory needs no name.
        let recovery =
            damaged_namespace_recovery(Path::new(INDEX_DIR), Path::new("/home/user/repo"));
        assert_eq!(recovery, db_recovery());
        assert!(!recovery.contains("CODEGRAPH_DIR"), "{recovery}");
    }

    #[test]
    fn an_io_error_on_an_index_windows_and_wsl_share_keeps_the_wsl_guidance() {
        let shared = open_error("/mnt/c/repo/.codegraph/codegraph.db", 10);
        assert_eq!(guidance_for(&shared, |_| true), None);
        let wsl = crate::wsl_shared_index::guidance_for(&shared, |_| true).expect("WSL guidance");
        assert!(wsl.contains("CODEGRAPH_DIR=.codegraph-wsl"), "{wsl}");
        // Off the shared drive the same failure gets the I/O hint.
        let guidance = guidance_for(&shared, |_| false).expect("guidance");
        assert!(guidance.starts_with("SQLITE_IOERR: "), "{guidance}");
    }

    #[test]
    fn an_io_error_from_a_rebuild_or_an_uninit_on_a_shared_index_keeps_the_wsl_guidance() {
        let shared = || open_error("/mnt/c/repo/.codegraph/codegraph.db", 10);
        let rebuild = anyhow::Error::new(crate::RebuildError::Store(shared()));
        let uninit = anyhow::Error::new(crate::UninitError::Store(shared()));
        for (label, error) in [("rebuild", &rebuild), ("uninit", &uninit)] {
            assert_eq!(guidance_for(error.as_ref(), |_| true), None, "{label}");
            // Off the shared drive the same failure gets the I/O hint.
            let guidance = guidance_for(error.as_ref(), |_| false).expect("guidance");
            assert!(
                guidance.starts_with("SQLITE_IOERR: "),
                "{label}: {guidance}"
            );
        }
    }
}
