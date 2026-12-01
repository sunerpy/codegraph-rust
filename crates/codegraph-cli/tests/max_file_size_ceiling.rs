//! A project's `indexing.max_file_size` cannot raise the read limit past the
//! ceiling.
//!
//! The project configuration `.codegraph/config.toml` travels with the
//! repository, so whoever writes the repository chooses its value. Above the
//! 16 MiB ceiling the value is clamped: a bigger file is recorded as oversize
//! and contributes no nodes, an index the previous extraction version built
//! with the raised limit is rebuilt rather than kept, and an incremental sync
//! agrees with a fresh `init`. A Godot scene over the limit leaves the uid
//! map, as its extraction leaves it unread, and a uid sidecar over it binds
//! no autoload while references are resolved. On Linux, a link to
//! `/proc/self/pagemap`, a regular file whose reported size is 0 and whose
//! content never ends, does not make `init` read until memory runs out.
//!
//! Each project lives in its own temporary directory; the 17 MiB source file
//! is written at run time, never committed.

mod upgrade_support;

use std::fs;
use std::path::{Path, PathBuf};

use codegraph_bench::oracle::{canonicalize_db, diff_canonical};
use codegraph_store::{CURRENT_STORAGE_PROTOCOL, ExtractionStatus, Store};
use upgrade_support::{TestDir, cli, index_paths, path_str, sqlite_file_uri, stage_state_slot};

/// The ceiling the clamp applies, 16 MiB (`MAX_FILE_SIZE_CEILING` in
/// `codegraph_core::config`).
const CEILING: u64 = 16 * 1024 * 1024;

/// The raised limit the project configuration asks for, 64 MiB.
const RAISED: u64 = 64 * 1024 * 1024;

/// Extraction version of the indexes v0.56.1 and earlier published, built
/// with the raised limit honoured.
const UNCLAMPED_EXTRACTION_VERSION: u64 = 23;

const BIG: &str = "src/big.ts";
const SMALL: &str = "src/small.ts";

/// What the size skip records for a file over the limit (`size_skip_result`).
const SIZE_SKIP: &str = "File exceeds max size";

/// A project whose configuration raises `max_file_size` to `limit`, holding a
/// small TypeScript file and, at [`BIG`], a 17 MiB one of simple declarations.
fn project_with_big_file(dir: &TestDir, limit: u64) -> PathBuf {
    let project = dir.path().join("project");
    write_config(&project, limit);
    write(&project, SMALL, "export function small() { return 1; }\n");
    write(&project, BIG, &big_source());
    project
}

fn write_config(project: &Path, limit: u64) {
    write(
        project,
        ".codegraph/config.toml",
        &format!("[app]\nname = \"ceiling\"\n\n[indexing]\nmax_file_size = {limit}\n"),
    );
}

fn write(project: &Path, relative: &str, contents: &str) {
    let path = project.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// 17 MiB of `export const bigN = "x…x";` lines, 8 KiB each, so a parse of
/// the whole file stays a few thousand nodes.
fn big_source() -> String {
    let target = 17 * 1024 * 1024;
    let pad = "x".repeat(8 * 1024);
    let mut text = String::with_capacity(target + pad.len() + 64);
    let mut index = 0;
    while text.len() < target {
        text.push_str(&format!("export const big{index} = \"{pad}\";\n"));
        index += 1;
    }
    assert!(text.len() as u64 > CEILING && (text.len() as u64) < RAISED);
    text
}

fn run(args: &[&str]) {
    let run = cli(args);
    assert!(
        run.ok,
        "codegraph {args:?} failed\nstdout:\n{}\nstderr:\n{}",
        run.stdout, run.stderr
    );
}

fn init(project: &Path) {
    run(&["init", path_str(project)]);
}

fn sync(project: &Path) {
    run(&["sync", path_str(project)]);
}

fn db(project: &Path) -> PathBuf {
    index_paths(project).current_db()
}

/// `immutable=1` takes no lock and leaves no `-wal`/`-shm` beside the index.
fn read_only(project: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        format!("{}?immutable=1", sqlite_file_uri(&db(project))),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open the index read-only")
}

/// The `files` row of `path`: its node count and recorded errors.
fn file_row(project: &Path, path: &str) -> Option<(i64, Option<String>)> {
    let conn = read_only(project);
    let mut statement = conn
        .prepare("SELECT node_count, errors FROM files WHERE path = ?1")
        .unwrap();
    let mut rows = statement
        .query_map([path], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    rows.next().map(|row| row.unwrap())
}

fn nodes_of(project: &Path, path: &str) -> i64 {
    read_only(project)
        .query_row(
            "SELECT COUNT(*) FROM nodes WHERE file_path = ?1",
            [path],
            |row| row.get(0),
        )
        .unwrap()
}

fn node_named(project: &Path, name: &str) -> bool {
    read_only(project)
        .query_row(
            "SELECT COUNT(*) FROM nodes WHERE name = ?1",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        > 0
}

/// [`BIG`] is recorded as over the ceiling, not the raised limit, and has no
/// nodes.
fn assert_big_is_oversize(project: &Path, when: &str) {
    let (node_count, errors) =
        file_row(project, BIG).unwrap_or_else(|| panic!("{when}: {BIG} has no files row"));
    let errors = errors.unwrap_or_default();
    let nodes = nodes_of(project, BIG);
    assert!(
        errors.contains(SIZE_SKIP) && errors.contains(&format!(" > {CEILING})")),
        "{when}: {BIG} must be recorded as over the {CEILING}-byte ceiling, \
         not extracted under the configured {RAISED}; errors {errors:?}, \
         node_count {node_count}, {nodes} nodes"
    );
    assert_eq!(node_count, 0, "{when}: {BIG} node_count");
    assert_eq!(nodes, 0, "{when}: nodes of {BIG}");
}

/// `project`'s index equals that of a fresh `init` of the same tree, built in
/// its own directory.
fn assert_equals_fresh_init(project: &Path, label: &str, small: &str) {
    let peer_dir = TestDir::new(&format!("ceiling-{label}-fresh"));
    let peer = project_with_big_file(&peer_dir, RAISED);
    write(&peer, SMALL, small);
    init(&peer);
    let fresh = canonicalize_db(&db(&peer)).expect("canonicalize the fresh index");
    let synced = canonicalize_db(&db(project)).expect("canonicalize the synced index");
    if let Err(report) = diff_canonical(&fresh, &synced, None) {
        panic!("{label}: the index differs from a fresh init of the same tree:\n{report}");
    }
}

/// Plants in `project`'s index what an earlier extraction version left behind
/// when it honoured the raised limit: a node of [`BIG`] (a copy of
/// `small`'s row) and a `files` row without the size skip.
fn seed_unclamped_node(project: &Path) {
    let conn = rusqlite::Connection::open(db(project)).expect("open the index for writing");
    let columns: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('nodes')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|column| column.unwrap())
        .collect();
    let select: Vec<String> = columns
        .iter()
        .map(|column| match column.as_str() {
            "id" => format!("'function:{}'", "e".repeat(32)),
            "name" | "qualified_name" => "'seededUnclamped'".to_string(),
            "file_path" => format!("'{BIG}'"),
            other => format!("\"{other}\""),
        })
        .collect();
    let inserted = conn
        .execute(
            &format!(
                "INSERT INTO nodes ({}) SELECT {} FROM nodes \
                 WHERE file_path = ?1 AND name = 'small'",
                columns
                    .iter()
                    .map(|column| format!("\"{column}\""))
                    .collect::<Vec<_>>()
                    .join(", "),
                select.join(", ")
            ),
            [SMALL],
        )
        .expect("seed a node of the big file");
    assert_eq!(inserted, 1, "seed exactly one node");
    conn.execute(
        "UPDATE files SET node_count = node_count + 1, errors = NULL WHERE path = ?1",
        [BIG],
    )
    .expect("clear the size skip of the big file");
}

/// (a) A fresh `init` records the file over the ceiling as oversize.
#[test]
fn init_records_a_file_over_the_ceiling_as_oversize() {
    let dir = TestDir::new("ceiling-init");
    let project = project_with_big_file(&dir, RAISED);
    init(&project);
    assert_big_is_oversize(&project, "after init");
    assert!(
        node_named(&project, "small"),
        "the small file stays indexed"
    );
}

/// (b) An index the previous extraction version built with the raised limit
/// is outdated; `sync` rebuilds it into what a fresh `init` builds.
#[test]
fn sync_rebuilds_an_index_built_with_the_raised_limit() {
    let dir = TestDir::new("ceiling-upgrade");
    let project = project_with_big_file(&dir, RAISED);
    init(&project);
    seed_unclamped_node(&project);
    let paths = index_paths(&project);
    stage_state_slot(
        &paths,
        2,
        CURRENT_STORAGE_PROTOCOL,
        UNCLAMPED_EXTRACTION_VERSION,
        "current",
    );
    assert_eq!(
        Store::extraction_status(&paths),
        ExtractionStatus::Outdated {
            built: UNCLAMPED_EXTRACTION_VERSION
        },
        "an index of extraction version {UNCLAMPED_EXTRACTION_VERSION} was built \
         with the raised limit honoured and must classify as outdated"
    );

    sync(&project);

    assert_eq!(
        Store::extraction_status(&paths),
        ExtractionStatus::Current,
        "the rebuilt index must be current"
    );
    assert!(
        !node_named(&project, "seededUnclamped"),
        "the rebuild must drop the planted node"
    );
    assert_big_is_oversize(&project, "after the rebuild");
    assert_equals_fresh_init(
        &project,
        "upgrade",
        &fs::read_to_string(project.join(SMALL)).unwrap(),
    );
}

/// (c) With only the small file changed, `sync` keeps the file over the
/// ceiling oversize and agrees with a fresh `init`.
#[test]
fn sync_of_a_small_change_agrees_with_a_fresh_init() {
    let dir = TestDir::new("ceiling-sync");
    let project = project_with_big_file(&dir, RAISED);
    init(&project);
    let small = "export function small() { return 1; }\n\
                 export function smallAgain() { return 2; }\n";
    write(&project, SMALL, small);

    sync(&project);

    assert!(
        node_named(&project, "smallAgain"),
        "sync must pick up the change to the small file"
    );
    assert_equals_fresh_init(&project, "sync", small);
    assert_big_is_oversize(&project, "after sync");
}

/// The project `max_file_size` of the Godot case, 8 KiB.
const GODOT_LIMIT: u64 = 8 * 1024;

/// A Godot project whose configuration sets `max_file_size` to `limit` and
/// whose `run/main_scene` is `uid://big_scene_0`, held by `big.tscn`, a
/// 12 KiB scene whose own uid is `scene_uid` (the same length either way).
fn godot_project(dir: &TestDir, limit: u64, scene_uid: &str) -> PathBuf {
    let project = dir.path().join("project");
    write_config(&project, limit);
    write(
        &project,
        "project.godot",
        "config_version=5\n\n[application]\nrun/main_scene=\"uid://big_scene_0\"\n",
    );
    let mut scene = format!("[gd_scene format=3 uid=\"uid://{scene_uid}\"]\n\n");
    while scene.len() < 12 * 1024 {
        scene.push_str("[node name=\"Root\" type=\"Node\"]\n");
    }
    write(&project, "big.tscn", &scene);
    project
}

/// A scene larger than `max_file_size` leaves the uid map, as its extraction
/// as a source file records it by size alone: the main scene it holds
/// resolves as an unknown uid would, with no `main_scene` node, and the index
/// equals that of a project whose scene carries another uid. Under a limit
/// that fits the scene the main scene resolves. A `sync` that re-extracts
/// `project.godot` applies the same limit.
#[test]
fn a_scene_over_max_file_size_leaves_the_uid_map() {
    let dir = TestDir::new("ceiling-godot");
    let project = godot_project(&dir, GODOT_LIMIT, "big_scene_0");
    init(&project);
    assert!(
        !node_named(&project, "main_scene"),
        "a scene over max_file_size must not resolve a uid"
    );
    let other_dir = TestDir::new("ceiling-godot-other");
    let other = godot_project(&other_dir, GODOT_LIMIT, "big_scene_1");
    init(&other);
    let subject = canonicalize_db(&db(&project)).expect("canonicalize the subject");
    let control = canonicalize_db(&db(&other)).expect("canonicalize the control");
    if let Err(report) = diff_canonical(&control, &subject, None) {
        panic!("the over-limit scene still changes the graph:\n{report}");
    }
    edit_project_godot(&project);
    sync(&project);
    assert!(
        !node_named(&project, "main_scene"),
        "sync must not resolve the uid of a scene over max_file_size"
    );

    let fits_dir = TestDir::new("ceiling-godot-fits");
    let fits = godot_project(&fits_dir, 64 * 1024, "big_scene_0");
    init(&fits);
    assert!(
        node_named(&fits, "main_scene"),
        "a scene within max_file_size resolves its uid"
    );
    edit_project_godot(&fits);
    sync(&fits);
    assert!(
        node_named(&fits, "main_scene"),
        "sync resolves the uid of a scene within max_file_size"
    );
}

/// Change `project.godot` so the next `sync` extracts it again.
fn edit_project_godot(project: &Path) {
    write(
        project,
        "project.godot",
        "; edited\nconfig_version=5\n\n[application]\nrun/main_scene=\"uid://big_scene_0\"\n",
    );
}

/// A Godot project whose configuration sets `max_file_size` to
/// [`GODOT_LIMIT`] and whose `project.godot` autoloads `GameFlow` by
/// `uid://gf`, a uid only the sidecar `game_flow.gd.uid` names, padded to
/// `sidecar_len` bytes. `main.gd` calls `GameFlow.start()`.
fn godot_autoload_project(dir: &TestDir, sidecar_len: usize) -> PathBuf {
    let project = dir.path().join("project");
    write_config(&project, GODOT_LIMIT);
    write(
        &project,
        "project.godot",
        "config_version=5\n\n[application]\n\nconfig/name=\"R\"\n\n\
         [autoload]\n\nGameFlow=\"*uid://gf\"\n",
    );
    write(
        &project,
        "game_flow.gd",
        "extends Node\n\nfunc start():\n\tpass\n",
    );
    write(&project, "main.gd", MAIN_GD);
    let mut sidecar = String::from("uid://gf\n");
    while sidecar.len() < sidecar_len {
        sidecar.push('\n');
    }
    write(&project, "game_flow.gd.uid", &sidecar);
    project
}

const MAIN_GD: &str = "extends Node\n\nfunc _ready():\n\tGameFlow.start()\n";

/// Whether the index holds the `calls` edge `main.gd::_ready ->
/// game_flow.gd::start` that the autoload binding resolves.
fn autoload_call_resolved(project: &Path) -> bool {
    read_only(project)
        .query_row(
            "SELECT COUNT(*) FROM edges e \
             JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target \
             WHERE e.kind = 'calls' AND s.file_path = 'main.gd' AND s.name = '_ready' \
             AND t.file_path = 'game_flow.gd' AND t.name = 'start'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        > 0
}

/// Change `main.gd` so the next `sync` resolves its references again.
fn edit_main_gd(project: &Path) {
    write(project, "main.gd", &format!("# edited\n{MAIN_GD}"));
}

/// A uid sidecar over `max_file_size` binds no autoload while references are
/// resolved: `GameFlow.start()` stays unresolved after `init` and after a
/// `sync` that re-resolves `main.gd`, where a sidecar within the limit
/// resolves it both times. `init` resolves through the whole-graph
/// `SnapshotResolutionContext` and the `sync` through a
/// `StoreResolutionContext`; each must answer `max_file_size` with the
/// project's limit, not the trait's 1 MiB default.
#[test]
fn a_uid_sidecar_over_max_file_size_binds_no_autoload() {
    let dir = TestDir::new("ceiling-godot-autoload");
    let project = godot_autoload_project(&dir, 12 * 1024);
    init(&project);
    assert!(
        !autoload_call_resolved(&project),
        "init: a sidecar over max_file_size must not bind the autoload"
    );
    edit_main_gd(&project);
    sync(&project);
    assert!(
        !autoload_call_resolved(&project),
        "sync: a sidecar over max_file_size must not bind the autoload"
    );

    let fits_dir = TestDir::new("ceiling-godot-autoload-fits");
    let fits = godot_autoload_project(&fits_dir, 0);
    init(&fits);
    assert!(
        autoload_call_resolved(&fits),
        "init: a sidecar within max_file_size binds the autoload"
    );
    edit_main_gd(&fits);
    sync(&fits);
    assert!(
        autoload_call_resolved(&fits),
        "sync: a sidecar within max_file_size binds the autoload"
    );
}

/// The address-space limit of the `init` under test. It bounds what an
/// unbounded read can take from the host; a normal `init` of a small tree
/// stays far below it.
#[cfg(target_os = "linux")]
const ADDRESS_SPACE_LIMIT: u64 = 4 * 1024 * 1024 * 1024;

/// The peak resident set the `init` may reach.
#[cfg(target_os = "linux")]
const PEAK_RSS_LIMIT_KIB: i64 = 200 * 1024;

/// How long the `init` may run before it is killed and the test fails.
#[cfg(target_os = "linux")]
const INIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// A committed configuration that raises the limit as far as TOML allows,
/// plus a committed link to `/proc/self/pagemap`: `init` succeeds without
/// reading until memory runs out. `wait4` reports the child's own peak RSS.
#[cfg(target_os = "linux")]
#[test]
fn init_beside_a_pagemap_link_neither_fails_nor_exhausts_memory() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let dir = TestDir::new("ceiling-pagemap");
    let project = dir.path().join("project");
    write_config(&project, i64::MAX as u64);
    write(&project, SMALL, "export function small() { return 1; }\n");
    std::os::unix::fs::symlink("/proc/self/pagemap", project.join(BIG)).unwrap();

    let stdout = dir.path().join("init.out");
    let stderr = dir.path().join("init.err");
    let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
    command
        .arg("init")
        .arg(&project)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1")
        .env_remove("CODEGRAPH_DIR")
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout).unwrap())
        .stderr(fs::File::create(&stderr).unwrap());
    // SAFETY: the closure runs between fork and exec and only calls
    // async-signal-safe `setrlimit`.
    unsafe {
        command.pre_exec(|| {
            let limit = |resource, value| {
                let bound = libc::rlimit {
                    rlim_cur: value,
                    rlim_max: value,
                };
                if libc::setrlimit(resource, &bound) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            };
            limit(libc::RLIMIT_AS, ADDRESS_SPACE_LIMIT)?;
            limit(libc::RLIMIT_CORE, 0)
        });
    }
    let child = command.spawn().expect("spawn codegraph init");
    let pid = libc::pid_t::try_from(child.id()).unwrap();

    let deadline = Instant::now() + INIT_DEADLINE;
    let mut status = 0;
    // SAFETY: an all-zero `rusage` is a valid value for `wait4` to overwrite.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let mut killed = false;
    loop {
        // SAFETY: `pid` is this test's unreaped child; the out-pointers are live.
        let reaped = unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut usage) };
        assert_ne!(reaped, -1, "wait4: {}", std::io::Error::last_os_error());
        if reaped == pid {
            break;
        }
        if !killed && Instant::now() >= deadline {
            // SAFETY: the child is not reaped yet, so `pid` is still its pid.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            killed = true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(child);

    let stderr = fs::read_to_string(&stderr).unwrap_or_default();
    let tail: String = stderr
        .lines()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    let exited = libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
    let peak_kib = usage.ru_maxrss;
    assert!(!killed, "init ran past {INIT_DEADLINE:?}; stderr:\n{tail}");
    assert_eq!(
        exited,
        Some(0),
        "init beside a link to /proc/self/pagemap must succeed (wait status \
         {status:#x}, peak RSS {} MiB); stderr:\n{tail}",
        peak_kib / 1024
    );
    assert!(
        peak_kib < PEAK_RSS_LIMIT_KIB,
        "init beside a link to /proc/self/pagemap peaked at {} MiB of RSS, \
         over {} MiB",
        peak_kib / 1024,
        PEAK_RSS_LIMIT_KIB / 1024
    );
    assert!(
        node_named(&project, "small"),
        "the small file stays indexed"
    );
}
