//! A project's `indexing.max_file_size` cannot raise the read limit past the
//! ceiling.
//!
//! The project configuration `.codegraph/config.toml` travels with the
//! repository, so whoever writes the repository chooses its value. Above the
//! 16 MiB ceiling the value is clamped: a bigger file is recorded as oversize
//! and contributes no nodes, an index the previous extraction version built
//! with the raised limit is rebuilt rather than kept, and an incremental sync
//! agrees with a fresh `init`. On Linux, a link to `/proc/self/pagemap`, a
//! regular file whose reported size is 0 and whose content never ends, does
//! not make `init` read until memory runs out.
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
