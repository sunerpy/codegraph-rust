//! Upgrading the indexes the releases at extraction version 24 wrote.
//!
//! `tests/fixtures/upgrade_v0_56_2/codegraph.db` and
//! `tests/fixtures/upgrade_v0_57/codegraph.db` are the schema-10 databases the
//! released v0.56.2 and v0.57.0 binaries (extraction version 24) wrote for the
//! mini corpus. v0.56.2 publishes its `current` state slot without a database
//! binding; v0.57.0, like v0.56.3, names in it the binding it recorded in the
//! database. Each test plants one of them in a fresh project namespace and
//! stages the state slot its release publishes for that project, with the
//! binding read from the database: a slot copied from the directory the
//! release wrote it in would name another project. It then upgrades the index
//! through the paths a user hits: `codegraph sync` from the shell, the catch-up
//! sync a daemon or MCP session runs when it first opens the project, and a
//! cold `serve --mcp` session in the default daemon mode, whose daemon must
//! upgrade the index before it starts serving. Each must read the namespace as
//! outdated, neither current nor replaced, rebuild it from source, and leave an
//! index at the current schema and extraction version whose canonical graph
//! equals a fresh `init` of the same tree, its state slot naming the binding of
//! the rebuilt database. `upgrade_from_v054.rs`, `upgrade_from_v055.rs` and
//! `upgrade_from_v056.rs` run the same paths over older indexes.
//!
//! An outdated state slot is never compared with the database beside it, so a
//! slot naming a binding its database does not record reads as outdated too;
//! no read serves that database, and the upgrade rebuilds the index from
//! source without keeping a row of it. A session with automatic initialization
//! on upgrades an outdated index the same way and never builds it as a
//! missing one.
//!
//! `tests/fixtures/upgrade_v0_57_workspaces/` holds a project, `app/`, whose
//! `workspaces` entry names `../sibling`, the folder beside it, and the
//! database v0.57.0 wrote for it. That release took the sibling's package for
//! a member of the project and bound the import of it, and the call through
//! it, to the project's own unrelated `pad`. The database holds both edges; a
//! read refuses it as outdated, and once `codegraph sync` or a cold session's
//! daemon has rebuilt the index, neither edge is there, from the first answer
//! the session serves on.

mod upgrade_support;

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::{Duration, Instant};

use codegraph_core::IndexPaths;
use codegraph_store::{CURRENT_STORAGE_PROTOCOL, ExtractionStatus, Store, classify};
use upgrade_support::*;

/// Extraction version v0.56.2, v0.56.3 and v0.57.0 published.
const V0_57_EXTRACTION_VERSION: u64 = 24;

/// A release whose index the tests upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Release {
    /// Its `current` state slot names no binding.
    V0_56_2,
    /// Its `current` state slot names the binding its database records.
    V0_57_0,
}

impl Release {
    fn name(self) -> &'static str {
        match self {
            Self::V0_56_2 => "v0.56.2",
            Self::V0_57_0 => "v0.57.0",
        }
    }

    /// The release in a test directory's name.
    fn label(self) -> &'static str {
        match self {
            Self::V0_56_2 => "v0562",
            Self::V0_57_0 => "v0570",
        }
    }

    fn database(self) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(match self {
            Self::V0_56_2 => "tests/fixtures/upgrade_v0_56_2/codegraph.db",
            Self::V0_57_0 => "tests/fixtures/upgrade_v0_57/codegraph.db",
        })
    }

    /// The binding the release's `current` state slot names: the one its
    /// database records, or none.
    fn published_binding(self) -> Option<String> {
        match self {
            Self::V0_56_2 => None,
            Self::V0_57_0 => Some(
                recorded_binding(&self.database()).expect("v0.57.0's database records a binding"),
            ),
        }
    }

    /// Stage the `current` state slot the release publishes, at `sequence`.
    fn stage_current(self, paths: &IndexPaths, sequence: u64) {
        match self.published_binding() {
            None => stage_state_slot(
                paths,
                sequence,
                CURRENT_STORAGE_PROTOCOL,
                V0_57_EXTRACTION_VERSION,
                "current",
            ),
            Some(binding) => stage_state_slot_bound(
                paths,
                sequence,
                CURRENT_STORAGE_PROTOCOL,
                V0_57_EXTRACTION_VERSION,
                "current",
                &binding,
            ),
        }
    }

    /// Stage both state slots as the release's `uninit --force` leaves them:
    /// the `uninitialized` record it publishes, which names no binding in
    /// either release, beside the `current` record before it, which still
    /// names v0.57.0's binding.
    #[cfg(unix)]
    fn leave_its_uninit(self, paths: &IndexPaths) {
        stage_state_slot(
            paths,
            2,
            CURRENT_STORAGE_PROTOCOL,
            V0_57_EXTRACTION_VERSION,
            "uninitialized",
        );
        let [_, companion] = paths.state_slots();
        let record = state_slot_record(
            paths,
            1,
            CURRENT_STORAGE_PROTOCOL,
            V0_57_EXTRACTION_VERSION,
            "current",
            self.published_binding().as_deref(),
        );
        fs::write(&companion, record).expect("stage the current slot the uninit left");
    }
}

#[test]
fn cli_sync_upgrades_a_v0_56_2_index_to_the_current_schema_and_extraction() {
    cli_sync_upgrades(Release::V0_56_2);
}

#[test]
fn cli_sync_upgrades_a_v0_57_0_index_to_the_current_schema_and_extraction() {
    cli_sync_upgrades(Release::V0_57_0);
}

fn cli_sync_upgrades(release: Release) {
    let label = format!("cli-{}", release.label());
    let dir = TestDir::new(&label);
    let project = plant(&dir, release);

    let sync = cli(&["sync", path_str(&project)]);
    assert!(
        sync.ok,
        "sync over a {} index failed:\nstdout:\n{}\nstderr:\n{}",
        release.name(),
        sync.stdout,
        sync.stderr
    );

    assert_upgraded(&project, release, &label);
}

#[test]
fn catch_up_sync_upgrades_a_v0_56_2_index_to_the_current_schema_and_extraction() {
    catch_up_sync_upgrades(Release::V0_56_2);
}

#[test]
fn catch_up_sync_upgrades_a_v0_57_0_index_to_the_current_schema_and_extraction() {
    catch_up_sync_upgrades(Release::V0_57_0);
}

fn catch_up_sync_upgrades(release: Release) {
    let label = format!("catch-up-{}", release.label());
    let dir = TestDir::new(&label);
    let project = plant(&dir, release);

    // The catch-up a daemon or MCP session runs when it first opens a project.
    codegraph_watch::sync_project_once(&project).unwrap_or_else(|error| {
        panic!(
            "catch-up sync over a {} index failed: {error:#}",
            release.name()
        )
    });

    assert_upgraded(&project, release, &label);
}

#[cfg(unix)]
#[test]
fn a_cold_mcp_session_upgrades_a_v0_56_2_index_through_its_daemon() {
    a_cold_mcp_session_upgrades_through_its_daemon(Release::V0_56_2);
}

#[cfg(unix)]
#[test]
fn a_cold_mcp_session_upgrades_a_v0_57_0_index_through_its_daemon() {
    a_cold_mcp_session_upgrades_through_its_daemon(Release::V0_57_0);
}

/// The default daemon mode: a cold `serve --mcp` session answers direct and
/// spawns the project's daemon, which must upgrade the index first, then serve
/// it and keep it live.
#[cfg(unix)]
fn a_cold_mcp_session_upgrades_through_its_daemon(release: Release) {
    let label = format!("daemon-{}", release.label());
    let dir = TestDir::new(&label);
    let project = plant(&dir, release);
    let paths = index_paths(&project);
    let mut session = cold::Session::start(&project, dir.path());

    wait_until_current(&paths, release, &session);
    cold::wait_for_daemon(&project, &session);
    assert_upgraded(&project, release, &label);

    let marker = "upgradedDaemonSessionMarker";
    fs::write(
        project.join("src/upgraded.ts"),
        format!("export function {marker}(): number {{\n  return 1;\n}}\n"),
    )
    .unwrap();
    session.wait_for_symbol(marker, "src/upgraded.ts");
    session.close();
    cold::shutdown_daemon(&project);
}

#[cfg(unix)]
#[test]
fn a_cold_mcp_session_leaves_a_v0_56_2_uninit_alone() {
    a_cold_mcp_session_leaves_an_older_uninit_alone(Release::V0_56_2);
}

#[cfg(unix)]
#[test]
fn a_cold_mcp_session_leaves_a_v0_57_0_uninit_alone() {
    a_cold_mcp_session_leaves_an_older_uninit_alone(Release::V0_57_0);
}

/// A daemon never undoes an older `uninit --force`. That leaves an
/// `uninitialized` slot at the older extraction version beside the `current`
/// one before it, a tombstone, and no database, which the state gate
/// classifies as `uninitialized`, like this version's own uninit; the daemon
/// must not try to upgrade it, must leave all of it alone, and must refuse to
/// start.
#[cfg(unix)]
fn a_cold_mcp_session_leaves_an_older_uninit_alone(release: Release) {
    let dir = TestDir::new(&format!("daemon-uninit-{}", release.label()));
    let project = dir.path().join("project");
    copy_tree(&mini_fixture(), &project);
    let init = cli(&["init", path_str(&project)]);
    assert!(init.ok, "init failed: {}", init.stderr);
    let uninit = cli(&["uninit", "--force", path_str(&project)]);
    assert!(uninit.ok, "uninit failed: {}", uninit.stderr);
    let paths = index_paths(&project);
    release.leave_its_uninit(&paths);
    let uninitialized = ExtractionStatus::Uninitialized;
    assert_eq!(Store::extraction_status(&paths), uninitialized);
    assert!(paths.tombstone().is_file(), "uninit leaves its tombstone");
    assert!(!paths.current_db().exists(), "uninit removes the database");
    let slots = state_slot_bytes(&paths);

    let session = cold::Session::start(&project, dir.path());
    let log = cold::wait_for_daemon_log(
        &paths,
        "refusing to start a daemon for",
        "state-gated Store open rejected",
        &session,
    );
    assert!(
        !paths.current_db().exists(),
        "the daemon recreated the database an uninit removed:\n{log}"
    );
    assert!(paths.tombstone().is_file(), "the tombstone must stay");
    assert_eq!(Store::extraction_status(&paths), uninitialized);
    assert_eq!(
        state_slot_bytes(&paths),
        slots,
        "the state slots must not move"
    );
    assert!(
        !cold::daemon_live(&project),
        "no daemon may serve this index"
    );
    assert!(
        log.contains("index state is uninitialized"),
        "the daemon must refuse the uninit as uninitialized:\n{log}"
    );
    assert!(
        !log.contains("upgrading an index an older codegraph built"),
        "the daemon must not try to upgrade an uninit:\n{log}"
    );
    session.close();
}

#[cfg(unix)]
#[test]
fn a_daemon_whose_upgrade_fails_still_refuses_a_v0_56_2_index() {
    a_daemon_whose_upgrade_fails_still_refuses_the_outdated_index(Release::V0_56_2);
}

#[cfg(unix)]
#[test]
fn a_daemon_whose_upgrade_fails_still_refuses_a_v0_57_0_index() {
    a_daemon_whose_upgrade_fails_still_refuses_the_outdated_index(Release::V0_57_0);
}

/// A failed upgrade is a failed migration: the daemon stops before its startup
/// gate, and nothing changes. Here the project config cannot be parsed, so the
/// upgrade fails before it takes the index lease.
#[cfg(unix)]
fn a_daemon_whose_upgrade_fails_still_refuses_the_outdated_index(release: Release) {
    let dir = TestDir::new(&format!("daemon-failed-upgrade-{}", release.label()));
    let project = plant(&dir, release);
    let paths = index_paths(&project);
    fs::write(paths.config_toml(), "[indexing\n").unwrap();
    let database = fs::read(paths.current_db()).unwrap();
    let slots = state_slot_bytes(&paths);

    let session = cold::Session::start(&project, dir.path());
    let log = cold::wait_for_daemon_log(
        &paths,
        "refusing to start a daemon for",
        "could not upgrade its outdated index",
        &session,
    );
    assert_eq!(
        Store::extraction_status(&paths),
        ExtractionStatus::Outdated {
            built: V0_57_EXTRACTION_VERSION
        }
    );
    assert_eq!(
        fs::read(paths.current_db()).unwrap(),
        database,
        "a failed upgrade must leave the database as it was"
    );
    assert_eq!(
        state_slot_bytes(&paths),
        slots,
        "the state slots must not move"
    );
    assert!(
        !cold::daemon_live(&project),
        "no daemon may serve this index"
    );
    assert!(
        !log.contains("state-gated Store open"),
        "a failed upgrade must stop the daemon before its startup gate:\n{log}"
    );
    session.close();
}

/// The upgrade a daemon runs rebuilds only a complete older index. Each
/// namespace below is one `codegraph sync` would still migrate. Neither
/// release names a binding in a `building` slot.
#[test]
fn the_daemon_upgrade_skips_an_interrupted_v0_56_2_build() {
    the_daemon_upgrade_skips_an_interrupted_older_build(Release::V0_56_2);
}

#[test]
fn the_daemon_upgrade_skips_an_interrupted_v0_57_0_build() {
    the_daemon_upgrade_skips_an_interrupted_older_build(Release::V0_57_0);
}

fn the_daemon_upgrade_skips_an_interrupted_older_build(release: Release) {
    let dir = TestDir::new(&format!("skip-building-{}", release.label()));
    let project = plant(&dir, release);
    stage_state_slot(
        &index_paths(&project),
        3,
        CURRENT_STORAGE_PROTOCOL,
        V0_57_EXTRACTION_VERSION,
        "building",
    );
    assert_upgrade_skipped_untouched(&project, "records phase building");
}

#[test]
fn the_daemon_upgrade_skips_a_v0_56_2_index_with_a_tombstone() {
    the_daemon_upgrade_skips_an_older_index_with_a_tombstone(Release::V0_56_2);
}

#[test]
fn the_daemon_upgrade_skips_a_v0_57_0_index_with_a_tombstone() {
    the_daemon_upgrade_skips_an_older_index_with_a_tombstone(Release::V0_57_0);
}

fn the_daemon_upgrade_skips_an_older_index_with_a_tombstone(release: Release) {
    let dir = TestDir::new(&format!("skip-tombstone-{}", release.label()));
    let project = plant(&dir, release);
    fs::write(index_paths(&project).tombstone(), b"uninitialized\n").unwrap();
    assert_upgrade_skipped_untouched(&project, "tombstone is present");
}

#[test]
fn the_daemon_upgrade_skips_a_v0_56_2_index_without_its_database() {
    the_daemon_upgrade_skips_an_older_index_without_its_database(Release::V0_56_2);
}

#[test]
fn the_daemon_upgrade_skips_a_v0_57_0_index_without_its_database() {
    the_daemon_upgrade_skips_an_older_index_without_its_database(Release::V0_57_0);
}

fn the_daemon_upgrade_skips_an_older_index_without_its_database(release: Release) {
    let dir = TestDir::new(&format!("skip-missing-db-{}", release.label()));
    let project = plant(&dir, release);
    fs::remove_file(index_paths(&project).current_db()).unwrap();
    assert_upgrade_skipped_untouched(&project, "database is missing");
}

/// A binding the v0.57.0 database does not record.
const ANOTHER_BINDING: &str = "0123456789abcdef0123456789abcdef";

/// The name the planted database gives one of mini's functions, so a database
/// that kept its rows would differ from a fresh `init` of the tree.
const SWAPPED_IN_MARKER: &str = "swappedInDatabaseMarker";

/// `codegraph sync` over a v0.57.0 index whose state slot names a binding its
/// database does not record, as when another tree's database replaced the
/// one the slot published: the rebuild keeps nothing of that database.
#[test]
fn sync_rebuilds_a_v0_57_0_index_whose_slot_names_another_binding() {
    let label = "another-binding-sync";
    let dir = TestDir::new(label);
    let project = plant_a_database_the_slot_did_not_publish(&dir);

    let sync = cli(&["sync", path_str(&project)]);
    assert!(
        sync.ok,
        "sync over the index failed:\nstdout:\n{}\nstderr:\n{}",
        sync.stdout, sync.stderr
    );

    assert_rebuilt_without_the_planted_database(&project, label);
}

/// The upgrade a daemon runs before it serves, over the same index.
#[test]
fn the_daemon_upgrade_rebuilds_a_v0_57_0_index_whose_slot_names_another_binding() {
    let label = "another-binding-daemon";
    let dir = TestDir::new(label);
    let project = plant_a_database_the_slot_did_not_publish(&dir);

    match codegraph_watch::upgrade_outdated_index_once(&project).expect("daemon upgrade entry") {
        codegraph_watch::OutdatedUpgrade::Upgraded(_) => {}
        other => panic!("expected the upgrade to rebuild the index, got {other:?}"),
    }

    assert_rebuilt_without_the_planted_database(&project, label);
}

/// The v0.57.0 database with one function renamed, under a `current` slot at
/// extraction version 24 that names [`ANOTHER_BINDING`]. It reads as outdated,
/// not replaced: an outdated slot is never compared with its database. No
/// read serves it.
fn plant_a_database_the_slot_did_not_publish(dir: &TestDir) -> PathBuf {
    let project = plant_database(dir, Release::V0_57_0);
    let paths = index_paths(&project);
    assert_ne!(
        recorded_binding(&paths.current_db()).as_deref(),
        Some(ANOTHER_BINDING),
        "the slot must name a binding the database does not record"
    );
    rename_a_function(&paths.current_db(), SWAPPED_IN_MARKER);
    stage_state_slot_bound(
        &paths,
        2,
        CURRENT_STORAGE_PROTOCOL,
        V0_57_EXTRACTION_VERSION,
        "current",
        ANOTHER_BINDING,
    );
    assert_reads_as_outdated(
        &project,
        "a v0.57.0 index whose state slot names another binding",
    );

    let search = cli(&["search", SWAPPED_IN_MARKER, "-p", path_str(&project)]);
    assert!(
        !search.ok && !search.stdout.contains(SWAPPED_IN_MARKER),
        "a read must refuse the planted database:\nstdout:\n{}\nstderr:\n{}",
        search.stdout,
        search.stderr
    );
    assert!(
        search.stderr.contains("outdated"),
        "the read must refuse it as outdated: {}",
        search.stderr
    );
    project
}

/// Rename one of mini's functions in `db`.
fn rename_a_function(db: &Path, name: &str) {
    let conn = rusqlite::Connection::open(db).expect("open the planted database");
    let renamed = conn
        .execute(
            "UPDATE nodes SET name = ?1, qualified_name = ?1 WHERE id = \
             (SELECT id FROM nodes WHERE kind = 'function' ORDER BY id LIMIT 1)",
            [name],
        )
        .expect("rename a function");
    assert_eq!(renamed, 1, "the database holds a function to rename");
    conn.close().expect("close the planted database");
}

/// The index was rebuilt from source: it equals a fresh `init`, so no row of
/// the planted database survived, and its state slot names a new binding,
/// neither the one the database recorded nor the one the slot named.
fn assert_rebuilt_without_the_planted_database(project: &Path, label: &str) {
    assert_upgraded(project, Release::V0_57_0, label);
    assert_ne!(
        recorded_binding(&index_paths(project).current_db()).as_deref(),
        Some(ANOTHER_BINDING),
        "the rebuild must not adopt the binding the slot named"
    );
}

#[cfg(unix)]
#[test]
fn an_auto_init_session_upgrades_a_v0_56_2_index_instead_of_building_it() {
    an_auto_init_session_upgrades_instead_of_building(Release::V0_56_2);
}

#[cfg(unix)]
#[test]
fn an_auto_init_session_upgrades_a_v0_57_0_index_instead_of_building_it() {
    an_auto_init_session_upgrades_instead_of_building(Release::V0_57_0);
}

/// What automatic initialization says once this session started a build: the
/// answer while it runs, the answers when it stepped aside or failed, and the
/// session's notices when it starts, finishes or steps aside. An answer that
/// it did not run, or that the index is being built or changed now (as the
/// daemon's upgrade does), so the session started no build, names none.
#[cfg(unix)]
const AUTO_INIT_BUILD_WORDS: [&str; 6] = [
    "because automatic initialization is on",
    "so the build this session started stepped aside",
    "Automatic initialization of ",
    "Automatic initialization: building",
    "Automatic initialization built",
    "Automatic initialization stepped aside",
];

/// A cold session with `CODEGRAPH_MCP_AUTO_INIT=1`, launched in the root of a
/// git checkout, the one folder automatic initialization builds, finds an
/// index an older extraction version built there. Its daemon upgrades the
/// index, and automatic initialization, which builds only a missing index,
/// never starts a build: with a first-call wait of zero, a build it started
/// would answer that it is building.
#[cfg(unix)]
fn an_auto_init_session_upgrades_instead_of_building(release: Release) {
    let label = format!("auto-init-{}", release.label());
    let dir = TestDir::new(&label);
    let project = plant(&dir, release);
    make_a_git_checkout_root(&project);
    let paths = index_paths(&project);
    let mut session = cold::Session::start_with_env(
        &project,
        dir.path(),
        &[
            ("CODEGRAPH_MCP_AUTO_INIT", "1"),
            ("CODEGRAPH_MCP_AUTO_INIT_WAIT_MS", "0"),
        ],
    );

    let deadline = Instant::now() + cold::UPGRADED_WITHIN;
    let mut answers = Vec::new();
    loop {
        let answer = session.search("add");
        let served = answer.contains("src/math.ts");
        answers.push(answer);
        if served && Store::extraction_status(&paths) == ExtractionStatus::Current {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the {} index was not served within {:?}; answers:\n{}\nsession stderr:\n{}",
            release.name(),
            cold::UPGRADED_WITHIN,
            answers.join("\n---\n"),
            session.stderr()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    cold::wait_for_daemon(&project, &session);
    assert_upgraded(&project, release, &label);

    let log = fs::read_to_string(paths.daemon_log()).unwrap_or_default();
    assert!(
        log.contains("upgrading an index an older codegraph built"),
        "the daemon must upgrade the index:\n{log}"
    );
    let stderr = session.stderr();
    for text in answers.iter().chain([&stderr]) {
        let said: Vec<&str> = AUTO_INIT_BUILD_WORDS
            .into_iter()
            .filter(|words| text.contains(words))
            .collect();
        assert!(
            said.is_empty(),
            "automatic initialization started a build of the {} index ({said:?}):\n{text}",
            release.name()
        );
    }
    session.close();
    cold::shutdown_daemon(&project);
}

/// What `git init` leaves in `.git` that the root check of automatic
/// initialization reads: `HEAD` naming a branch, `objects/` and `refs/`.
#[cfg(unix)]
fn make_a_git_checkout_root(project: &Path) {
    let git = project.join(".git");
    fs::create_dir_all(git.join("objects")).unwrap();
    fs::create_dir_all(git.join("refs")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

/// Poll until the planted namespace reads as current.
#[cfg(unix)]
fn wait_until_current(paths: &IndexPaths, release: Release, session: &cold::Session) {
    let deadline = Instant::now() + cold::UPGRADED_WITHIN;
    while Store::extraction_status(paths) != ExtractionStatus::Current {
        assert!(
            Instant::now() < deadline,
            "the {} index was still {:?} {:?} after the cold session started;\n\
             daemon.log:\n{}\nsession stderr:\n{}",
            release.name(),
            Store::extraction_status(paths),
            cold::UPGRADED_WITHIN,
            fs::read_to_string(paths.daemon_log()).unwrap_or_default(),
            session.stderr()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Copy the mini corpus into `dir`, create a namespace with the current
/// binary, then replace its database with the one `release` wrote.
fn plant_database(dir: &TestDir, release: Release) -> PathBuf {
    let project = dir.path().join("project");
    copy_tree(&mini_fixture(), &project);
    let init = cli(&["init", path_str(&project)]);
    assert!(init.ok, "init failed: {}", init.stderr);
    let db = index_paths(&project).current_db();
    for sidecar in ["-wal", "-shm"] {
        let _ = fs::remove_file(PathBuf::from(format!("{}{sidecar}", db.display())));
    }
    fs::copy(release.database(), &db).expect("plant the release's database");
    project
}

/// [`plant_database`], then the `current` state slot `release` published
/// beside that database, which must read as outdated.
fn plant(dir: &TestDir, release: Release) -> PathBuf {
    let project = plant_database(dir, release);
    release.stage_current(&index_paths(&project), 2);
    assert_reads_as_outdated(&project, &format!("a {} index", release.name()));
    project
}

/// `status --json` reports `what` as outdated: not current, which would
/// serve the graph an older extraction built, and not replaced.
fn assert_reads_as_outdated(project: &Path, what: &str) {
    let status = cli(&["status", path_str(project), "--json"]);
    assert!(status.ok, "status on {what} failed: {}", status.stderr);
    let json: serde_json::Value = serde_json::from_str(&status.stdout).expect("status JSON");
    assert_eq!(
        json["extractionStatus"], "outdated",
        "{what} must read as outdated: {}",
        status.stdout
    );
    assert_eq!(
        Store::extraction_status(&index_paths(project)),
        ExtractionStatus::Outdated {
            built: V0_57_EXTRACTION_VERSION
        },
        "{what} must classify as outdated"
    );
}

/// [`assert_upgraded_like_a_fresh_init`], and the state slot names the binding
/// the rebuilt database records: a new one, not the one `release` published.
fn assert_upgraded(project: &Path, release: Release, label: &str) {
    assert_upgraded_like_a_fresh_init(project, label);
    let paths = index_paths(project);
    let recorded = recorded_binding(&paths.current_db());
    assert!(
        recorded.is_some(),
        "the database that replaced the {} index records no binding",
        release.name()
    );
    let slot = classify(&paths)
        .authoritative()
        .cloned()
        .expect("an authoritative state slot");
    assert_eq!(
        slot.record.database_binding, recorded,
        "the upgraded state slot must name the rebuilt database's binding"
    );
    if let Some(published) = release.published_binding() {
        assert_ne!(
            recorded,
            Some(published),
            "the upgrade must bind a new database, not keep the binding {} published",
            release.name()
        );
    }
}

/// The fixture of a project whose `workspaces` entry names a folder outside
/// it: `app/`, the project, beside `sibling/`, and `codegraph.db`, the
/// database v0.57.0 wrote for `app/`.
fn workspaces_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/upgrade_v0_57_workspaces")
}

/// Copy the fixture's `app/` and `sibling/` into `dir`, create a namespace
/// for `app/` with the current binary, then replace its database with the
/// one v0.57.0 wrote, under the `current` slot that release published for
/// the project, with the binding read from the database: it must read as
/// outdated.
fn plant_workspaces(dir: &TestDir) -> PathBuf {
    let fixture = workspaces_fixture();
    let project = dir.path().join("app");
    copy_tree(&fixture.join("app"), &project);
    copy_tree(&fixture.join("sibling"), &dir.path().join("sibling"));
    let init = cli(&["init", path_str(&project)]);
    assert!(init.ok, "init failed: {}", init.stderr);
    let paths = index_paths(&project);
    let db = paths.current_db();
    for sidecar in ["-wal", "-shm"] {
        let _ = fs::remove_file(PathBuf::from(format!("{}{sidecar}", db.display())));
    }
    fs::copy(fixture.join("codegraph.db"), &db).expect("plant the release's database");
    let binding = recorded_binding(&db).expect("v0.57.0's database records a binding");
    stage_state_slot_bound(
        &paths,
        2,
        CURRENT_STORAGE_PROTOCOL,
        V0_57_EXTRACTION_VERSION,
        "current",
        &binding,
    );
    assert_reads_as_outdated(
        &project,
        "a v0.57.0 index of a project whose workspaces entry leaves it",
    );
    project
}

/// The edges `db` holds from `src/main.ts` to the project's own `pad` in
/// `src/util.ts`, as `kind source`: only an import taken for a member of the
/// project binds them, by name.
fn edges_to_the_projects_own_pad(db: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open_with_flags(
        format!("{}?immutable=1", sqlite_file_uri(db)),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open the database read-only");
    let mut statement = conn
        .prepare(
            "SELECT e.kind, s.name FROM edges e \
             JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target \
             WHERE e.kind IN ('calls', 'imports') AND s.file_path = 'src/main.ts' \
             AND t.name = 'pad' AND t.file_path = 'src/util.ts' ORDER BY e.kind, s.name",
        )
        .expect("prepare the edge read");
    statement
        .query_map([], |row| {
            Ok(format!(
                "{} {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?
            ))
        })
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .expect("read the edges")
}

/// The upgraded index of the planted workspaces project is current at the
/// current schema and extraction version, equals a fresh `init` of a copy of
/// the same tree, holds no edge to the project's own `pad`, and its state
/// slot names the rebuilt database's binding, not the one v0.57.0 published.
fn assert_workspaces_index_rebuilt(project: &Path, label: &str) {
    let paths = index_paths(project);
    assert_eq!(
        Store::extraction_status(&paths),
        ExtractionStatus::Current,
        "the upgraded namespace must be current"
    );
    let db = paths.current_db();
    assert_eq!(
        edges_to_the_projects_own_pad(&db),
        Vec::<String>::new(),
        "the rebuilt index must not bind the import to the project's own pad"
    );
    let conn = rusqlite::Connection::open_with_flags(
        format!("{}?immutable=1", sqlite_file_uri(&db)),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open the upgraded database");
    let schema: i64 = conn
        .query_row("SELECT MAX(version) FROM schema_versions", [], |row| {
            row.get(0)
        })
        .expect("schema version");
    assert_eq!(
        schema,
        codegraph_store::migrations::CURRENT_SCHEMA_VERSION,
        "schema must be current"
    );
    let stamp: String = conn
        .query_row(
            "SELECT value FROM project_metadata WHERE key = 'indexed_with_extraction_version'",
            [],
            |row| row.get(0),
        )
        .expect("extraction stamp");
    assert_eq!(
        stamp,
        codegraph_store::CURRENT_EXTRACTION_VERSION.to_string()
    );
    drop(conn);

    let peer_dir = TestDir::new(&format!("{label}-fresh"));
    let fixture = workspaces_fixture();
    let peer = peer_dir.path().join("app");
    copy_tree(&fixture.join("app"), &peer);
    copy_tree(&fixture.join("sibling"), &peer_dir.path().join("sibling"));
    let init = cli(&["init", path_str(&peer)]);
    assert!(init.ok, "fresh init failed: {}", init.stderr);
    let upgraded = codegraph_bench::oracle::canonicalize_db(&db).expect("canonicalize upgraded");
    let fresh = codegraph_bench::oracle::canonicalize_db(&index_paths(&peer).current_db())
        .expect("canonicalize fresh");
    if let Err(report) = codegraph_bench::oracle::diff_canonical(&fresh, &upgraded, None) {
        panic!("the upgraded index differs from a fresh init:\n{report}");
    }

    let recorded = recorded_binding(&db);
    assert!(
        recorded.is_some(),
        "the rebuilt database records no binding"
    );
    let slot = classify(&paths)
        .authoritative()
        .cloned()
        .expect("an authoritative state slot");
    assert_eq!(
        slot.record.database_binding, recorded,
        "the upgraded state slot must name the rebuilt database's binding"
    );
    assert_ne!(
        recorded,
        recorded_binding(&fixture.join("codegraph.db")),
        "the upgrade must bind a new database"
    );
}

/// `codegraph sync` over the index v0.57.0 wrote for a project whose
/// `workspaces` entry names `../sibling`: before it, the database holds the
/// call and the import bound to the project's own `pad`, and a read refuses
/// the outdated index without showing them; after it, neither edge is there
/// and `callees` of `run` names nothing.
#[test]
fn cli_sync_drops_the_edges_v0_57_0_bound_through_a_workspaces_entry_outside_the_project() {
    let label = "workspaces-cli";
    let dir = TestDir::new(label);
    let project = plant_workspaces(&dir);
    assert_eq!(
        edges_to_the_projects_own_pad(&index_paths(&project).current_db()),
        ["calls run", "imports main.ts"],
        "v0.57.0's index binds the import and the call to the project's own pad"
    );

    let before = cli(&["callees", "run", "-p", path_str(&project)]);
    assert!(
        !before.ok && !before.stdout.contains("util.ts"),
        "a read must refuse the outdated index:\nstdout:\n{}\nstderr:\n{}",
        before.stdout,
        before.stderr
    );
    assert!(
        before.stderr.contains("outdated"),
        "the read must refuse it as outdated: {}",
        before.stderr
    );

    let sync = cli(&["sync", path_str(&project)]);
    assert!(
        sync.ok,
        "sync over the index failed:\nstdout:\n{}\nstderr:\n{}",
        sync.stdout, sync.stderr
    );
    assert_workspaces_index_rebuilt(&project, label);
    let after = cli(&["callees", "run", "-p", path_str(&project), "--json"]);
    assert!(
        after.ok && !after.stdout.contains("util.ts"),
        "callees of run after the upgrade:\nstdout:\n{}\nstderr:\n{}",
        after.stdout,
        after.stderr
    );
}

/// The same index under a cold `serve --mcp` session in the default daemon
/// mode: no answer the session gives, from its first on, names the
/// project's own `pad` as a callee of `run`, and once the daemon serves, the
/// index it rebuilt holds neither edge.
#[cfg(unix)]
#[test]
fn a_cold_mcp_session_never_serves_the_edges_v0_57_0_bound_through_a_workspaces_entry_outside_the_project()
 {
    let label = "workspaces-daemon";
    let dir = TestDir::new(label);
    let project = plant_workspaces(&dir);
    let paths = index_paths(&project);
    assert_eq!(
        edges_to_the_projects_own_pad(&paths.current_db()),
        ["calls run", "imports main.ts"],
        "v0.57.0's index binds the import and the call to the project's own pad"
    );
    let mut session = cold::Session::start(&project, dir.path());

    let deadline = Instant::now() + cold::UPGRADED_WITHIN;
    let mut answers = Vec::new();
    loop {
        let answer = session.tool_text("codegraph_callees", serde_json::json!({ "symbol": "run" }));
        let served =
            answer.contains("No callees found for \"run\"") || answer.contains("Callees of run");
        answers.push(answer);
        if served && Store::extraction_status(&paths) == ExtractionStatus::Current {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the index was not served within {:?}; answers:\n{}\nsession stderr:\n{}",
            cold::UPGRADED_WITHIN,
            answers.join("\n---\n"),
            session.stderr()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let named: Vec<&String> = answers
        .iter()
        .filter(|answer| answer.contains("util.ts"))
        .collect();
    assert!(
        named.is_empty(),
        "an answer named the project's own pad as a callee of run:\n{}",
        named
            .iter()
            .map(|answer| answer.as_str())
            .collect::<Vec<_>>()
            .join("\n---\n")
    );
    assert!(
        answers
            .last()
            .is_some_and(|answer| answer.contains("No callees found for \"run\"")),
        "the served answer names no callee of run: {answers:?}"
    );
    cold::wait_for_daemon(&project, &session);
    assert_workspaces_index_rebuilt(&project, label);
    session.close();
    cold::shutdown_daemon(&project);
}
