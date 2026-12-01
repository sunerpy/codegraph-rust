//! Upgrading an index the previous release wrote.
//!
//! `tests/fixtures/upgrade_v0_56/codegraph.db` is the schema-10 database the
//! released v0.56.1 binary (extraction version 23) wrote for the mini corpus.
//! Each test plants it in a fresh project namespace, stages the state slot that
//! release publishes (`phase=current`, extraction version 23), and upgrades it
//! through the paths a user hits: `codegraph sync` from the shell, the catch-up
//! sync a daemon or MCP session runs when it first opens the project, and a cold
//! `serve --mcp` session in the default daemon mode, whose daemon must upgrade
//! the index before it starts serving. Each must classify the namespace as
//! outdated, rebuild it from source, and leave an index at the current schema
//! and extraction version whose canonical graph equals a fresh `init` of the
//! same tree. `upgrade_from_v054.rs` and `upgrade_from_v055.rs` run the same
//! paths over v0.54.0's and v0.55.2's indexes.
//!
//! Indexes of extraction version 23 and earlier may hold rows whose path is not
//! the stored form of a project-relative path (`../outside/x.ts`, `a\b.ts`,
//! `./src/app.ts`): an older scan stored names the index cannot keep exactly.
//! The last case plants such rows and proves the upgrade drops every one.

mod upgrade_support;

use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use codegraph_bench::oracle::{canonicalize_db, diff_canonical};
#[cfg(unix)]
use codegraph_core::project_path::is_stored_form;
use codegraph_store::CURRENT_STORAGE_PROTOCOL;
#[cfg(unix)]
use codegraph_store::{ExtractionStatus, Store};
use upgrade_support::*;

/// Extraction version the v0.56.1 release published.
const V0_56_EXTRACTION_VERSION: u64 = 23;

#[test]
fn cli_sync_upgrades_a_v0_56_index_to_the_current_schema_and_extraction() {
    let dir = TestDir::new("cli");
    let project = plant_v0_56_index(&dir);

    let status = cli(&["status", path_str(&project), "--json"]);
    assert!(
        status.ok,
        "status on a v0.56.1 index failed: {}",
        status.stderr
    );
    let json: serde_json::Value = serde_json::from_str(&status.stdout).expect("status JSON");
    assert_eq!(
        json["extractionStatus"], "outdated",
        "a v0.56.1 index must read as outdated: {}",
        status.stdout
    );

    let sync = cli(&["sync", path_str(&project)]);
    assert!(
        sync.ok,
        "sync over a v0.56.1 index failed:\nstdout:\n{}\nstderr:\n{}",
        sync.stdout, sync.stderr
    );

    assert_upgraded_like_a_fresh_init(&project, "cli");
}

#[test]
fn catch_up_sync_upgrades_a_v0_56_index_to_the_current_schema_and_extraction() {
    let dir = TestDir::new("catch-up");
    let project = plant_v0_56_index(&dir);

    // The catch-up a daemon or MCP session runs when it first opens a project.
    codegraph_watch::sync_project_once(&project).expect("catch-up sync over a v0.56.1 index");

    assert_upgraded_like_a_fresh_init(&project, "catch-up");
}

/// The default daemon mode: a cold `serve --mcp` session answers direct and
/// spawns the project's daemon, which used to refuse an `outdated` index at its
/// startup gate, so nothing ever upgraded it and every tool call failed until a
/// manual `codegraph sync`. The daemon must upgrade the index first, then serve
/// it and keep it live.
#[cfg(unix)]
#[test]
fn a_cold_mcp_session_upgrades_a_v0_56_index_through_its_daemon() {
    let dir = TestDir::new("daemon");
    let project = plant_v0_56_index(&dir);
    let paths = index_paths(&project);
    let mut session = cold::Session::start(&project, dir.path());

    let deadline = std::time::Instant::now() + cold::UPGRADED_WITHIN;
    while Store::extraction_status(&paths) != ExtractionStatus::Current {
        assert!(
            std::time::Instant::now() < deadline,
            "the v0.56.1 index was still {:?} {:?} after the cold session started;\n\
             daemon.log:\n{}\nsession stderr:\n{}",
            Store::extraction_status(&paths),
            cold::UPGRADED_WITHIN,
            fs::read_to_string(paths.daemon_log()).unwrap_or_default(),
            session.stderr()
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    cold::wait_for_daemon(&project, &session);
    assert_upgraded_like_a_fresh_init(&project, "daemon");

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

/// A daemon never undoes an older `uninit --force`. That leaves an
/// `uninitialized` slot at the older extraction version, a tombstone, and no
/// database, which the state gate classifies as `uninitialized`, like this
/// version's own uninit; the daemon must not try to upgrade it, must leave all
/// of it alone, and must refuse to start.
#[cfg(unix)]
#[test]
fn a_cold_mcp_session_leaves_an_older_uninit_alone() {
    let dir = TestDir::new("daemon-uninit");
    let project = dir.path().join("project");
    copy_tree(&mini_fixture(), &project);
    let init = cli(&["init", path_str(&project)]);
    assert!(init.ok, "init failed: {}", init.stderr);
    let uninit = cli(&["uninit", "--force", path_str(&project)]);
    assert!(uninit.ok, "uninit failed: {}", uninit.stderr);
    let paths = index_paths(&project);
    stage_state_slot(
        &paths,
        3,
        CURRENT_STORAGE_PROTOCOL,
        V0_56_EXTRACTION_VERSION,
        "uninitialized",
    );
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

/// A failed upgrade is a failed migration: the daemon stops before its startup
/// gate, and nothing changes. Here the project config cannot be parsed, so the
/// upgrade fails before it takes the index lease.
#[cfg(unix)]
#[test]
fn a_daemon_whose_upgrade_fails_still_refuses_the_outdated_index() {
    let dir = TestDir::new("daemon-failed-upgrade");
    let project = plant_v0_56_index(&dir);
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
            built: V0_56_EXTRACTION_VERSION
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
/// namespace below is one `codegraph sync` would still migrate.
#[test]
fn the_daemon_upgrade_skips_an_interrupted_older_build() {
    let dir = TestDir::new("skip-building");
    let project = plant_v0_56_index(&dir);
    stage_state_slot(
        &index_paths(&project),
        3,
        CURRENT_STORAGE_PROTOCOL,
        V0_56_EXTRACTION_VERSION,
        "building",
    );
    assert_upgrade_skipped_untouched(&project, "records phase building");
}

#[test]
fn the_daemon_upgrade_skips_an_older_index_with_a_tombstone() {
    let dir = TestDir::new("skip-tombstone");
    let project = plant_v0_56_index(&dir);
    fs::write(index_paths(&project).tombstone(), b"uninitialized\n").unwrap();
    assert_upgrade_skipped_untouched(&project, "tombstone is present");
}

#[test]
fn the_daemon_upgrade_skips_an_older_index_without_its_database() {
    let dir = TestDir::new("skip-missing-db");
    let project = plant_v0_56_index(&dir);
    fs::remove_file(index_paths(&project).current_db()).unwrap();
    assert_upgrade_skipped_untouched(&project, "database is missing");
}

/// Copy the mini corpus into `dir`, create a namespace with the current binary,
/// then replace its database and state slot with what v0.56.1 left behind.
fn plant_v0_56_index(dir: &TestDir) -> PathBuf {
    plant_index(dir, &v0_56_database(), V0_56_EXTRACTION_VERSION)
}

fn v0_56_database() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/upgrade_v0_56/codegraph.db")
}

/// Paths an extraction-version-23 index may hold that are not the stored form
/// of a project-relative path: outside the root, a name with a backslash, and
/// two spellings of indexed files that are not their stored form.
#[cfg(unix)]
const OUT_OF_FORM_PATHS: [&str; 4] = [
    "../outside/x.ts",
    "src/a\\b.ts",
    "./src/app.ts",
    "src//math.ts",
];

/// The tables and columns that store a project-relative path.
#[cfg(unix)]
const PATH_COLUMNS: [(&str, &str); 5] = [
    ("files", "path"),
    ("nodes", "file_path"),
    ("unresolved_refs", "file_path"),
    ("resolved_refs", "file_path"),
    ("synthesis_inputs", "file_path"),
];

/// An index of extraction version 23 that holds rows outside the stored form
/// is outdated: `sync` rebuilds it from source, and no such row survives.
/// The tree beside it holds the decoys an older scan stored: a file outside
/// the root and, inside it, a name with a backslash.
#[cfg(unix)]
#[test]
fn sync_drops_the_out_of_form_rows_of_a_v0_56_index() {
    let dir = TestDir::new("out-of-form");
    let project = decoy_tree(&dir);
    let init = cli(&["init", path_str(&project)]);
    assert!(init.ok, "init failed: {}", init.stderr);
    let paths = index_paths(&project);
    plant_out_of_form_rows(&paths.current_db());
    assert_eq!(
        out_of_form_rows(&paths.current_db()).len(),
        2 * OUT_OF_FORM_PATHS.len(),
        "each planted path holds a file row and a node row"
    );
    stage_state_slot(
        &paths,
        2,
        CURRENT_STORAGE_PROTOCOL,
        V0_56_EXTRACTION_VERSION,
        "current",
    );

    let sync = cli(&["sync", path_str(&project)]);
    assert!(
        sync.ok,
        "sync over the planted index failed:\nstdout:\n{}\nstderr:\n{}",
        sync.stdout, sync.stderr
    );

    let left = out_of_form_rows(&paths.current_db());
    assert!(
        left.is_empty(),
        "rows outside the stored form survived the sync: {left:?}"
    );
    assert_eq!(
        Store::extraction_status(&paths),
        ExtractionStatus::Current,
        "the rebuilt namespace must be current"
    );
    let peer_dir = TestDir::new("out-of-form-fresh");
    let peer = decoy_tree(&peer_dir);
    let fresh = cli(&["init", path_str(&peer)]);
    assert!(fresh.ok, "fresh init failed: {}", fresh.stderr);
    let upgraded = canonicalize_db(&paths.current_db()).expect("canonicalize upgraded index");
    let fresh =
        canonicalize_db(&index_paths(&peer).current_db()).expect("canonicalize fresh index");
    if let Err(report) = diff_canonical(&fresh, &upgraded, None) {
        panic!("the upgraded index differs from a fresh init:\n{report}");
    }
}

/// The mini corpus at `dir/project`, a file at `dir/outside/x.ts` outside the
/// root, and `src/a\b.ts`, whose name the index cannot store.
#[cfg(unix)]
fn decoy_tree(dir: &TestDir) -> PathBuf {
    let project = dir.path().join("project");
    copy_tree(&mini_fixture(), &project);
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("x.ts"),
        "export function outsideTheRoot(): number {\n  return 1;\n}\n",
    )
    .unwrap();
    fs::write(
        project.join("src/a\\b.ts"),
        "export function backslashName(): number {\n  return 2;\n}\n",
    )
    .unwrap();
    project
}

/// For each of [`OUT_OF_FORM_PATHS`], copy the file row of `src/math.ts` and
/// one of its nodes under that path, the rows an older scan left behind.
#[cfg(unix)]
fn plant_out_of_form_rows(db: &Path) {
    let conn = rusqlite::Connection::open(db).expect("open the index to plant rows");
    for (index, path) in OUT_OF_FORM_PATHS.iter().enumerate() {
        let files = copy_row(
            &conn,
            "files",
            "path = 'src/math.ts'",
            &[("path", format!("'{}'", path.replace('\'', "''")))],
        );
        assert_eq!(files, 1, "plant one file row at {path:?}");
        let name = format!("'plantedOutOfForm{index}'");
        let nodes = copy_row(
            &conn,
            "nodes",
            "file_path = 'src/math.ts' AND kind <> 'file' \
             ORDER BY id LIMIT 1",
            &[
                ("id", format!("'function:{index:032x}'")),
                ("name", name.clone()),
                ("qualified_name", name),
                ("file_path", format!("'{}'", path.replace('\'', "''"))),
            ],
        );
        assert_eq!(nodes, 1, "plant one node row at {path:?}");
    }
}

/// Insert a copy of the rows of `table` that `filter` selects, with the
/// columns in `replace` set to the given SQL literals.
#[cfg(unix)]
fn copy_row(
    conn: &rusqlite::Connection,
    table: &str,
    filter: &str,
    replace: &[(&str, String)],
) -> usize {
    let columns: Vec<String> = conn
        .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|column| column.unwrap())
        .collect();
    let select: Vec<String> = columns
        .iter()
        .map(|column| {
            replace
                .iter()
                .find(|(name, _)| name == column)
                .map(|(_, literal)| literal.clone())
                .unwrap_or_else(|| format!("\"{column}\""))
        })
        .collect();
    let quoted: Vec<String> = columns
        .iter()
        .map(|column| format!("\"{column}\""))
        .collect();
    conn.execute(
        &format!(
            "INSERT INTO {table} ({}) SELECT {} FROM {table} WHERE {filter}",
            quoted.join(", "),
            select.join(", ")
        ),
        [],
    )
    .unwrap_or_else(|error| panic!("copy a row of {table}: {error}"))
}

/// Every stored path in [`PATH_COLUMNS`] that is not in stored form, as
/// `table.column = path`.
#[cfg(unix)]
fn out_of_form_rows(db: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open_with_flags(
        format!("{}?immutable=1", sqlite_file_uri(db)),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open the index read-only");
    let mut found = Vec::new();
    for (table, column) in PATH_COLUMNS {
        let mut statement = conn
            .prepare(&format!("SELECT DISTINCT \"{column}\" FROM {table}"))
            .unwrap();
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap();
        for path in rows {
            let path = path.unwrap();
            if !is_stored_form(&path) {
                found.push(format!("{table}.{column} = {path:?}"));
            }
        }
    }
    found.sort();
    found
}
