//! A file another handle holds on Windows, through both drivers and a fresh
//! index: what `unreadable.rs` checks with file modes on Unix.
//!
//! A handle that opens a file without sharing it makes every other open of
//! the file for reading fail with a sharing violation
//! (`ERROR_SHARING_VIOLATION`), and a handle that locks the whole file makes
//! every other read of it fail with a lock violation (`ERROR_LOCK_VIOLATION`);
//! either way the file still stats as it did. Rust names no kind for either
//! error, so the index names them itself: the row of such a file records the
//! error `read failed: SharingViolation` or `read failed: LockViolation`, and
//! while the same violation refuses the read, nothing is pending for it.
//!
//! A sync takes a matching stat for an unchanged file only once it has opened
//! the file the way it reads it, so a file held without sharing since the
//! last index is read again and gets the row a fresh index of the held file
//! records. A locked file still opens, so a sync keeps its row until its stat
//! moves; only a fresh index of a locked file is checked here.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use codegraph_bench::oracle::{canonicalize_db, diff_canonical};
use codegraph_store::Store;
use codegraph_watch::PendingChanges;
use serde_json::{Value, json};

use super::{METADATA_PREFIXES, comparable_rows, readable_difference};
use crate::support::{self, Graph};

/// A module whose function the other file calls.
const A_TS: &str = "export function foo(): number {\n  return 1;\n}\n";
/// Imports and calls [`A_TS`]'s function.
const B_TS: &str =
    "import { foo } from \"./a\";\n\nexport function bar(): number {\n  return foo() + 1;\n}\n";

/// The `errors` of the row a read refused by a sharing violation leaves.
const SHARING_VIOLATION: &str = "read failed: SharingViolation";
/// The `errors` of the row a read refused by a lock violation leaves.
const LOCK_VIOLATION: &str = "read failed: LockViolation";

/// `ERROR_SHARING_VIOLATION`: another handle has the file open without
/// sharing it for reading.
const ERROR_SHARING_VIOLATION: i32 = 32;
/// `ERROR_LOCK_VIOLATION`: another handle has locked the part of the file
/// a read asked for.
const ERROR_LOCK_VIOLATION: i32 = 33;

/// A project tree in a temporary directory of its own.
struct Tree {
    label: &'static str,
    root: PathBuf,
    _dir: assert_fs::TempDir,
}

impl Tree {
    /// `files` written under a root directory called `label`, each stamped
    /// with [`support::base_mtime`]; nothing indexed yet.
    #[track_caller]
    fn new(label: &'static str, files: &[(&str, &str)]) -> Self {
        let dir = assert_fs::TempDir::new().expect("create a temporary project directory");
        let root = dir.path().join(label);
        fs::create_dir_all(&root).unwrap_or_else(|err| panic!("create {}: {err}", root.display()));
        for &(path, contents) in files {
            support::write_file(&root, path, contents, support::base_mtime());
        }
        Self {
            label,
            root,
            _dir: dir,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(support::checked_relative(relative))
    }

    /// Runs `codegraph init`, which must exit 0.
    #[track_caller]
    fn init(&self) {
        support::codegraph(&self.root, [OsStr::new("init"), self.root.as_os_str()]);
    }

    /// The `cli` driver: `codegraph sync`, which must exit 0.
    #[track_caller]
    fn cli_sync(&self) {
        support::codegraph(&self.root, [OsStr::new("sync"), self.root.as_os_str()]);
    }

    /// The `watch` driver: the in-process sync of exactly `changed`.
    #[track_caller]
    fn watch_sync(&self, changed: &[&str]) {
        codegraph_watch::sync_changed_paths(
            &self.root,
            self.db(),
            changed.iter().map(|path| self.path(path)),
        )
        .unwrap_or_else(|err| panic!("[{}] watcher-path sync of {changed:?}: {err:#}", self.label));
    }

    /// What `codegraph status --json` reports pending, as added, modified
    /// and removed paths; the index must be current.
    #[track_caller]
    fn status_pending(&self) -> PendingChanges {
        let output = support::codegraph(
            &self.root,
            [
                OsStr::new("status"),
                self.root.as_os_str(),
                OsStr::new("--json"),
            ],
        );
        let status: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("[{}] status --json is not JSON: {err}", self.label));
        assert_eq!(
            status["extractionStatus"], "current",
            "[{}] status --json: {status:#}",
            self.label
        );
        let paths = |key: &str| -> Vec<String> {
            status["pendingChanges"][key]
                .as_array()
                .unwrap_or_else(|| panic!("[{}] no pendingChanges.{key}: {status:#}", self.label))
                .iter()
                .map(|path| path.as_str().expect("a pending path").to_string())
                .collect()
        };
        PendingChanges {
            added: paths("addedPaths"),
            modified: paths("modifiedPaths"),
            removed: paths("removedPaths"),
        }
    }

    /// The pending changes the index reports in-process; the full inventory
    /// must agree.
    #[track_caller]
    fn pending(&self) -> PendingChanges {
        let paths = support::index_paths(&self.root);
        let store =
            Store::open_for_read(&paths, Instant::now() + Duration::from_secs(30), || false)
                .unwrap_or_else(|err| panic!("[{}] open the index for reading: {err}", self.label));
        let (pending, source) =
            codegraph_watch::pending_project_changes_detailed(&self.root, &store)
                .unwrap_or_else(|err| panic!("[{}] pending changes: {err:#}", self.label));
        let full = codegraph_watch::pending_full_inventory(&self.root, &store)
            .unwrap_or_else(|err| panic!("[{}] full inventory: {err:#}", self.label));
        assert_eq!(
            pending, full,
            "[{}] the {source:?} answer differs from the full inventory",
            self.label
        );
        pending
    }

    fn db(&self) -> PathBuf {
        support::db_path(&self.root)
    }

    #[track_caller]
    fn graph(&self) -> Graph {
        Graph::load(&self.db())
    }
}

/// `relative`'s size and modification time in `tree`.
#[track_caller]
fn stat_of(tree: &Tree, relative: &str) -> (u64, SystemTime) {
    let metadata = fs::metadata(tree.path(relative))
        .unwrap_or_else(|err| panic!("[{}] stat {relative}: {err}", tree.label));
    (
        metadata.len(),
        metadata.modified().expect("a modification time"),
    )
}

/// Opens `relative` in `tree` for reading without sharing it, as an editor
/// or a backup tool may, and checks that every other open of it for reading
/// is refused with a sharing violation while it still stats. The file stays
/// held until the returned handle is dropped.
#[track_caller]
fn hold_unshared(tree: &Tree, relative: &str) -> File {
    let path = tree.path(relative);
    // A virus scanner or an indexer may still have the file open for a
    // moment after it was written or read, and an open that shares nothing
    // is refused until it lets go; give it a few seconds.
    let deadline = Instant::now() + Duration::from_secs(10);
    let held = loop {
        match OpenOptions::new().read(true).share_mode(0).open(&path) {
            Ok(held) => break held,
            Err(err)
                if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => panic!("[{}] open {relative} without sharing: {err}", tree.label),
        }
    };
    match File::open(&path) {
        Err(err) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {}
        other => panic!(
            "[{}] {relative} must refuse another open while it is held: {other:?}",
            tree.label
        ),
    }
    if let Err(err) = fs::metadata(&path) {
        panic!(
            "[{}] {relative} must still stat while it is held: {err}",
            tree.label
        );
    }
    held
}

/// Locks the whole of `relative` in `tree`, as a database or a build tool
/// may, and checks that every other read of it is refused with a lock
/// violation while it still stats. The lock lasts until the returned handle
/// is dropped.
#[track_caller]
fn hold_locked(tree: &Tree, relative: &str) -> File {
    let path = tree.path(relative);
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap_or_else(|err| panic!("[{}] open {relative}: {err}", tree.label));
    held.try_lock()
        .unwrap_or_else(|err| panic!("[{}] lock {relative}: {err}", tree.label));
    match fs::read(&path) {
        Err(err) if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION) => {}
        other => panic!(
            "[{}] a read of {relative} must be refused while it is locked: {other:?}",
            tree.label
        ),
    }
    if let Err(err) = fs::metadata(&path) {
        panic!(
            "[{}] {relative} must still stat while it is held: {err}",
            tree.label
        );
    }
    held
}

/// The row of `path` in each of `trees` must be the row of a file whose read
/// `error` refused: that one error, and no node.
#[track_caller]
fn assert_read_failed(case: &str, trees: &[&Tree], path: &str, error: &str) {
    for tree in trees {
        let graph = tree.graph();
        let row = graph
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap_or_else(|| panic!("[{case}] the {} index has no row of {path}", tree.label));
        assert_eq!(
            (&row.errors, row.node_count),
            (&json!([error]), 0),
            "[{case}] the {} index's row of {path}",
            tree.label
        );
        assert!(
            graph.nodes.iter().all(|node| node.file_path != path),
            "[{case}] the {} index holds nodes of {path}\n{}",
            tree.label,
            graph.report()
        );
    }
}

/// Each synced tree must equal `fresh`, an index of the same disk state built
/// by `init`: every canonical row ([`canonicalize_db`]) and every metadata
/// row of [`METADATA_PREFIXES`]. Each then reports nothing pending.
#[track_caller]
fn assert_converges(case: &str, fresh: &Tree, synced: &[&Tree]) {
    let fresh_graph = fresh.graph();
    let expected = canonicalize_db(&fresh.db()).expect("canonicalize the fresh index");
    let mut divergent = Vec::new();
    for tree in synced {
        let actual = canonicalize_db(&tree.db()).expect("canonicalize the synced index");
        if let Err(diff) = diff_canonical(&expected, &actual, None) {
            divergent.push(format!(
                "=== {} driver: {} canonical difference(s) from a fresh index\n{}{diff}",
                tree.label,
                diff.entries().len(),
                readable_difference(&fresh_graph, &tree.graph()),
            ));
        }
        for prefix in METADATA_PREFIXES {
            let fresh_rows = comparable_rows(&fresh.db(), prefix);
            let rows = comparable_rows(&tree.db(), prefix);
            if rows != fresh_rows {
                divergent.push(format!(
                    "=== {} driver: the {prefix} rows differ from a fresh index\n\
                     synced: {rows:#?}\nfresh: {fresh_rows:#?}",
                    tree.label
                ));
            }
        }
    }
    assert!(
        divergent.is_empty(),
        "[{case}] a sync diverges from a fresh index\n{}\n=== fresh index\n{}",
        divergent.join("\n"),
        fresh_graph.report(),
    );
    for tree in synced {
        let pending = tree.pending();
        assert!(
            pending.is_empty(),
            "[{case}] the {} index still reports pending changes after its sync: {pending:?}",
            tree.label
        );
    }
}

/// A file indexed readable is then held open without sharing, its stat
/// unchanged: the inventory counts it modified, and each sync records the
/// sharing violation a fresh index of the held file records, after which
/// nothing is pending while it stays held.
#[test]
fn a_file_held_without_sharing_converges_on_its_sharing_violation() {
    const CASE: &str = "a_file_held_without_sharing_converges_on_its_sharing_violation";
    let files = [("src/a.ts", A_TS), ("src/b.ts", B_TS)];
    let cli = Tree::new("cli", &files);
    let watch = Tree::new("watch", &files);
    for tree in [&cli, &watch] {
        tree.init();
        assert!(
            !tree
                .graph()
                .edges_matching("function bar", "calls", "function foo")
                .is_empty(),
            "[{CASE}] the {} index of the readable tree has no call into src/a.ts",
            tree.label
        );
    }
    let before = [stat_of(&cli, "src/a.ts"), stat_of(&watch, "src/a.ts")];
    let _held_cli = hold_unshared(&cli, "src/a.ts");
    let _held_watch = hold_unshared(&watch, "src/a.ts");
    assert_eq!(
        [stat_of(&cli, "src/a.ts"), stat_of(&watch, "src/a.ts")],
        before,
        "[{CASE}] holding the file keeps its size and modification time"
    );
    let modified = PendingChanges {
        modified: vec!["src/a.ts".to_string()],
        ..PendingChanges::default()
    };
    assert_eq!(
        cli.status_pending(),
        modified,
        "[{CASE}] what codegraph status --json reports pending"
    );
    assert_eq!(
        watch.pending(),
        modified,
        "[{CASE}] the in-process pending changes"
    );
    cli.cli_sync();
    watch.watch_sync(&["src/a.ts"]);

    let fresh = Tree::new("fresh", &files);
    let _held_fresh = hold_unshared(&fresh, "src/a.ts");
    fresh.init();
    assert_read_failed(CASE, &[&fresh, &cli, &watch], "src/a.ts", SHARING_VIOLATION);
    assert_converges(CASE, &fresh, &[&cli, &watch]);
}

/// A file another handle has locked whole when the project is indexed: the
/// fresh index records the lock violation, and nothing is pending while the
/// lock holds.
#[test]
fn a_locked_file_is_recorded_as_a_lock_violation() {
    const CASE: &str = "a_locked_file_is_recorded_as_a_lock_violation";
    let fresh = Tree::new("fresh", &[("src/a.ts", A_TS), ("src/b.ts", B_TS)]);
    let _held = hold_locked(&fresh, "src/a.ts");
    fresh.init();
    assert_read_failed(CASE, &[&fresh], "src/a.ts", LOCK_VIOLATION);
    assert_eq!(
        fresh.status_pending(),
        PendingChanges::default(),
        "[{CASE}] what codegraph status --json reports pending while the file is locked"
    );
    assert_eq!(
        fresh.pending(),
        PendingChanges::default(),
        "[{CASE}] the in-process pending changes while the file is locked"
    );
}
