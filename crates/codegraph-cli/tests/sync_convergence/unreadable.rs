//! A file the index cannot read, through both drivers and a fresh index.
//!
//! Reading a file can fail for a reason other than its absence: here its
//! mode, or its directory's, denies the read. A fresh `init` and every sync
//! record such a file as one error row whose stamp matches no file on disk
//! (size -1, modification time 0, an empty content hash), with the language
//! its path gives, the error `read failed: <kind>`, and no node; the next
//! sync reads it again. A permission change moves neither a file's size nor
//! its modification time, so a sync skips a stored file whose stat matches
//! only once it has opened it the way it reads it, and the pending-change
//! inventory, full or through git, counts such a file as modified. A file
//! over `max_file_size` is stamped from its stat alone and never opened.
//!
//! A path at which the scan admits no file is no read failure, though a stat
//! of it is refused as one in a directory without its search bit is. Such a
//! directory refuses a lookup of every entry in it, but still lists the
//! entries with their types, and the scan goes by those: it admits a regular
//! file, descends into a directory, follows a file link whose target it can
//! stat and a directory link it can list, and passes by anything else. A
//! fresh index therefore has no row for a link the scan cannot follow, a file
//! behind one, a FIFO, or a file gone from the directory. A sync whose stat
//! and lookup of a stored path are both refused goes by the same listing,
//! whether the path was a regular file at the last full build, a link that
//! build followed and recorded, or neither: it records the error row of a
//! regular file and removes the row of any other path. So does each sync:
//! `codegraph sync`, the in-process one handed the paths, the one a framework
//! change makes extract every stored file again, and, on Linux, a live
//! watcher's. Only where a directory cannot be listed, so that no scan can
//! complete, does a sync tell a link by the record of the links the last full
//! build followed.
//!
//! Each case changes the permissions of an indexed tree, brings a `cli` tree
//! (`codegraph sync`) and a `watch` tree (`codegraph_watch::sync_changed_paths`
//! handed the changed path) up to date, and compares each with a fresh
//! `init` of the same disk state, as [`run_case`](super::run_case) does: every
//! canonical row and the metadata rows the matrix compares. The live-watcher
//! case runs `codegraph_watch::ProjectWatcher` on its `watch` tree instead,
//! and the case of a directory that cannot be listed compares the rows with
//! fixed ones, since no index of that disk state can be built. Unix only,
//! where `chmod` changes what a reader may open; root may open anything, so
//! each case says so and checks nothing when run as root.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use codegraph_bench::oracle::{canonicalize_db, diff_canonical};
use codegraph_store::Store;
use codegraph_watch::{PendingChanges, PendingSource};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use super::{METADATA_PREFIXES, comparable_rows, readable_difference};
use crate::support::{self, Graph};

/// A module whose function the other file calls.
const A_TS: &str = "export function foo(): number {\n  return 1;\n}\n";
/// Imports and calls [`A_TS`]'s function.
const B_TS: &str =
    "import { foo } from \"./a\";\n\nexport function bar(): number {\n  return foo() + 1;\n}\n";
/// A module in a subdirectory, which [`USES_SUB`] calls.
const SUB_TS: &str = "export function inner(): number {\n  return 3;\n}\n";
const USES_SUB: &str = "import { inner } from \"./sub/c\";\n\nexport function outer(): number {\n  return inner();\n}\n";
/// An index root configuration whose `max_file_size` keeps [`BIG_TS`] out
/// of extraction and [`SMALL_TS`] in.
const SIZE_LIMIT_CONFIG: &str = "[app]\nname = \"matrix\"\n\n[indexing]\nmax_file_size = 120\n";
const BIG_TS: &str = "// A file over the index root's max_file_size is recorded by its size alone, without being read.\nexport function big(): number {\n  return 9;\n}\n";
const SMALL_TS: &str = "export function small(): number {\n  return 1;\n}\n";

/// The `errors` of the row a denied read leaves.
const DENIED: &str = "read failed: PermissionDenied";

/// Repository-locating variables git exports to its hooks: a test repository
/// must not inherit the one a pre-push hook runs in.
const GIT_LOCAL_ENV: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// Whether a file's mode can keep this process from reading it: not when it
/// runs as root. Prints why a case checks nothing.
fn modes_apply(case: &str) -> bool {
    // SAFETY: `geteuid` takes nothing and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "[{case}] skipped: running as root, whom no file mode keeps out, so no file can be \
             made unreadable"
        );
        return false;
    }
    true
}

/// A project tree in a temporary directory of its own. Every mode it changes
/// is put back before the directory is removed, latest first, so a
/// directory without its search bit is removed too.
struct Tree {
    label: &'static str,
    root: PathBuf,
    /// Each entry whose mode changed, with the mode it had.
    modes: Vec<(PathBuf, u32)>,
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
            modes: Vec::new(),
            _dir: dir,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(support::checked_relative(relative))
    }

    /// The directory beside the project root, outside the project, which
    /// holds what a case's links name.
    fn outside_root(&self) -> PathBuf {
        self.root
            .parent()
            .expect("a project root has a parent")
            .join("outside")
    }

    /// `relative` in [`Tree::outside_root`].
    fn outside(&self, relative: &str) -> PathBuf {
        self.outside_root()
            .join(support::checked_relative(relative))
    }

    /// Writes `contents` to `relative` in [`Tree::outside_root`], stamped
    /// with [`support::base_mtime`].
    #[track_caller]
    fn write_outside(&self, relative: &str, contents: &str) {
        support::write_file(
            &self.outside_root(),
            relative,
            contents,
            support::base_mtime(),
        );
    }

    /// Creates `relative`, a symlink to `target`.
    #[track_caller]
    fn link(&self, relative: &str, target: &Path) {
        let link = self.path(relative);
        std::os::unix::fs::symlink(target, &link)
            .unwrap_or_else(|err| panic!("link {} to {}: {err}", link.display(), target.display()));
    }

    /// Sets the permission bits of `relative`, a file or a directory.
    #[track_caller]
    fn chmod(&mut self, relative: &str, mode: u32) {
        self.chmod_path(self.path(relative), mode);
    }

    /// Sets the permission bits of `path`, a file or a directory inside the
    /// tree's temporary directory.
    #[track_caller]
    fn chmod_path(&mut self, path: PathBuf, mode: u32) {
        let before = fs::symlink_metadata(&path)
            .unwrap_or_else(|err| panic!("stat {}: {err}", path.display()))
            .permissions()
            .mode()
            & 0o7777;
        self.modes.push((path.clone(), before));
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))
            .unwrap_or_else(|err| panic!("chmod {mode:o} {}: {err}", path.display()));
    }

    /// Writes `contents` to `relative` with the modification time of edit
    /// `generation` ([`support::edit_mtime`]).
    #[track_caller]
    fn write(&self, relative: &str, contents: &str, generation: u32) {
        support::write_file(
            &self.root,
            relative,
            contents,
            support::edit_mtime(generation),
        );
    }

    /// Makes the tree a git repository whose one commit holds every file,
    /// with the index directory excluded and no line-ending or case
    /// conversion, which would keep the git fast path off.
    #[track_caller]
    fn commit_all(&self) {
        self.git(&["init", "-q", "."]);
        let info = self.root.join(".git/info");
        fs::create_dir_all(&info).expect("create .git/info");
        fs::write(info.join("exclude"), ".codegraph/\n").expect("write .git/info/exclude");
        for (key, value) in [
            ("core.autocrlf", "false"),
            ("core.ignorecase", "false"),
            ("core.precomposeunicode", "false"),
        ] {
            self.git(&["config", key, value]);
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "init"]);
    }

    #[track_caller]
    fn git(&self, args: &[&str]) {
        let mut command = Command::new("git");
        for name in GIT_LOCAL_ENV {
            command.env_remove(name);
        }
        let output = command
            .args([
                "-c",
                "user.name=cg",
                "-c",
                "user.email=cg@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&self.root)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} in {}: {}",
            self.root.display(),
            String::from_utf8_lossy(&output.stderr)
        );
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

    /// The pending changes the index reports in-process, and which
    /// computation answered; the full inventory must agree.
    #[track_caller]
    fn pending(&self) -> (PendingChanges, PendingSource) {
        let paths = support::index_paths(&self.root);
        let store =
            Store::open_for_read(&paths, Instant::now() + Duration::from_secs(30), || false)
                .unwrap_or_else(|err| panic!("[{}] open the index for reading: {err}", self.label));
        let detailed = codegraph_watch::pending_project_changes_detailed(&self.root, &store)
            .unwrap_or_else(|err| panic!("[{}] pending changes: {err:#}", self.label));
        let full = codegraph_watch::pending_full_inventory(&self.root, &store)
            .unwrap_or_else(|err| panic!("[{}] full inventory: {err:#}", self.label));
        assert_eq!(
            detailed.0, full,
            "[{}] the {:?} answer differs from the full inventory",
            self.label, detailed.1
        );
        detailed
    }

    fn db(&self) -> PathBuf {
        support::db_path(&self.root)
    }

    #[track_caller]
    fn graph(&self) -> Graph {
        Graph::load(&self.db())
    }

    /// The stored row of `path`, read through an immutable connection.
    #[track_caller]
    fn file_row(&self, path: &str) -> Option<FileStamp> {
        let db = self.db();
        let conn = Connection::open_with_flags(
            immutable_uri(&db),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .unwrap_or_else(|err| panic!("open {}: {err}", db.display()));
        let row = conn.query_row(
            "SELECT size, modified_at, content_hash, language, node_count, errors, generated, \
             (SELECT count(*) FROM nodes WHERE nodes.file_path = files.path) \
             FROM files WHERE path = ?1",
            [path],
            |row| {
                Ok(FileStamp {
                    size: row.get(0)?,
                    modified_at: row.get(1)?,
                    content_hash: row.get(2)?,
                    language: row.get(3)?,
                    node_count: row.get(4)?,
                    errors: row
                        .get::<_, Option<String>>(5)?
                        .map(|text| serde_json::from_str(&text).expect("errors is JSON")),
                    generated: row.get(6)?,
                    nodes: row.get(7)?,
                })
            },
        );
        match row {
            Ok(stamp) => Some(stamp),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(err) => panic!("read the row of {path} in {}: {err}", db.display()),
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        for (path, mode) in self.modes.iter().rev() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(*mode));
        }
    }
}

/// One stored file row, with the number of nodes the file holds.
#[derive(Debug, PartialEq)]
struct FileStamp {
    size: i64,
    modified_at: i64,
    content_hash: String,
    language: String,
    node_count: i64,
    errors: Option<Value>,
    generated: bool,
    nodes: i64,
}

impl FileStamp {
    /// The row of a TypeScript file whose read `error` denied: a stamp no
    /// file on disk matches, and no node.
    fn read_failed(error: &str) -> Self {
        Self {
            size: -1,
            modified_at: 0,
            content_hash: String::new(),
            language: "typescript".to_string(),
            node_count: 0,
            errors: Some(json!([error])),
            generated: false,
            nodes: 0,
        }
    }
}

/// The `file:` URI of `db` that opens it with `immutable=1`: no lock, and no
/// `-wal` or `-shm` beside it, which the CLI would refuse.
fn immutable_uri(db: &Path) -> String {
    let mut uri = String::from("file:");
    for byte in db.to_str().expect("a UTF-8 index path").bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").expect("write to a String");
        }
    }
    uri.push_str("?immutable=1");
    uri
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

/// The file at `relative` must refuse this process a read: what the case's
/// mode change is for.
#[track_caller]
fn assert_unreadable(tree: &Tree, relative: &str) {
    match fs::File::open(tree.path(relative)) {
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {}
        other => panic!(
            "[{}] {relative} must refuse a read once its mode changed: {other:?}",
            tree.label
        ),
    }
}

/// The row of `path` in each of `trees` must be `expected`.
#[track_caller]
fn assert_rows(case: &str, trees: &[&Tree], path: &str, expected: &FileStamp) {
    for tree in trees {
        assert_eq!(
            tree.file_row(path).as_ref(),
            Some(expected),
            "[{case}] the {} index's row of {path}",
            tree.label
        );
    }
}

/// Changes as `pending` lists them.
fn changes(added: &[&str], modified: &[&str], removed: &[&str]) -> PendingChanges {
    let owned = |paths: &[&str]| paths.iter().map(|path| (*path).to_string()).collect();
    PendingChanges {
        added: owned(added),
        modified: owned(modified),
        removed: owned(removed),
    }
}

/// What `cli` and `watch` report pending before they sync: `expected`, from
/// `codegraph status --json` and in-process, where `source` must answer.
#[track_caller]
fn assert_pending(
    case: &str,
    cli: &Tree,
    watch: &Tree,
    expected: &PendingChanges,
    source: PendingSource,
) {
    assert_eq!(
        &cli.status_pending(),
        expected,
        "[{case}] what codegraph status --json reports pending"
    );
    let (pending, answered) = watch.pending();
    assert_eq!(
        answered, source,
        "[{case}] which computation answered (a system or global git attributes file keeps \
         the git fast path off)"
    );
    assert_eq!(
        &pending, expected,
        "[{case}] the in-process pending changes"
    );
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
        let (pending, _) = tree.pending();
        assert!(
            pending.is_empty(),
            "[{case}] the {} index still reports pending changes after its sync: {pending:?}",
            tree.label
        );
    }
}

/// `edge` of the probe notation must be in `graph`.
#[track_caller]
fn assert_edge(case: &str, label: &str, graph: &Graph, (source, kind, target): (&str, &str, &str)) {
    assert!(
        !graph.edges_matching(source, kind, target).is_empty(),
        "[{case}] the {label} index has no {source} -[{kind}]-> {target}\n{}",
        graph.report()
    );
}

/// The call [`B_TS`] makes into [`A_TS`].
const BAR_CALLS_FOO: (&str, &str, &str) = ("function bar", "calls", "function foo");

/// A file that cannot be read appears beside an indexed one that imports it:
/// the inventory counts it added, and each sync records the error row a
/// fresh index records.
#[test]
fn an_unreadable_file_appears() {
    const CASE: &str = "an_unreadable_file_appears";
    if !modes_apply(CASE) {
        return;
    }
    let mut cli = Tree::new("cli", &[("src/b.ts", B_TS)]);
    let mut watch = Tree::new("watch", &[("src/b.ts", B_TS)]);
    for tree in [&mut cli, &mut watch] {
        tree.init();
        tree.write("src/a.ts", A_TS, 1);
        tree.chmod("src/a.ts", 0o000);
        assert_unreadable(tree, "src/a.ts");
    }
    let added = changes(&["src/a.ts"], &[], &[]);
    assert_pending(CASE, &cli, &watch, &added, PendingSource::FullInventory);
    cli.cli_sync();
    watch.watch_sync(&["src/a.ts"]);

    let mut fresh = Tree::new("fresh", &[("src/a.ts", A_TS), ("src/b.ts", B_TS)]);
    fresh.chmod("src/a.ts", 0o000);
    fresh.init();
    let error_row = FileStamp::read_failed(DENIED);
    assert_rows(CASE, &[&fresh, &cli, &watch], "src/a.ts", &error_row);
    assert_converges(CASE, &fresh, &[&cli, &watch]);
}

/// A file indexed while it could not be read becomes readable, its size and
/// modification time as they were (a mode change moves neither): its error
/// row matches no stat, so the inventory counts it modified and each sync
/// reads it, as a fresh index of the readable tree does.
#[test]
fn an_unreadable_file_becomes_readable() {
    const CASE: &str = "an_unreadable_file_becomes_readable";
    if !modes_apply(CASE) {
        return;
    }
    let files = [("src/a.ts", A_TS), ("src/b.ts", B_TS)];
    let mut cli = Tree::new("cli", &files);
    let mut watch = Tree::new("watch", &files);
    for tree in [&mut cli, &mut watch] {
        tree.chmod("src/a.ts", 0o000);
        assert_unreadable(tree, "src/a.ts");
        tree.init();
    }
    assert_rows(
        CASE,
        &[&cli, &watch],
        "src/a.ts",
        &FileStamp::read_failed(DENIED),
    );
    for tree in [&mut cli, &mut watch] {
        let before = stat_of(tree, "src/a.ts");
        tree.chmod("src/a.ts", 0o644);
        assert_eq!(
            stat_of(tree, "src/a.ts"),
            before,
            "[{CASE}] the mode change keeps the size and modification time"
        );
    }
    let modified = changes(&[], &["src/a.ts"], &[]);
    assert_pending(CASE, &cli, &watch, &modified, PendingSource::FullInventory);
    cli.cli_sync();
    watch.watch_sync(&["src/a.ts"]);

    let fresh = Tree::new("fresh", &files);
    fresh.init();
    assert_edge(CASE, "fresh", &fresh.graph(), BAR_CALLS_FOO);
    assert_converges(CASE, &fresh, &[&cli, &watch]);
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// A file indexed readable stops being readable, its size and modification
/// time unchanged: the inventory counts it modified, the git fast path
/// answering when `git` makes each tree a repository whose commit holds the
/// file, and each sync replaces the file's nodes with the error row a fresh
/// index of the same disk state records.
fn file_becomes_unreadable(case: &str, git: bool) {
    if !modes_apply(case) {
        return;
    }
    if git && !git_available() {
        eprintln!("[{case}] skipped: no git");
        return;
    }
    let files = [("src/a.ts", A_TS), ("src/b.ts", B_TS)];
    let mut cli = Tree::new("cli", &files);
    let mut watch = Tree::new("watch", &files);
    for tree in [&mut cli, &mut watch] {
        if git {
            tree.commit_all();
            // git compares a staged file's change time to the second, so it
            // misses a mode change in the second it staged the file; a file
            // touched since it was staged is read by every `git status`,
            // which then lists it once the read is refused.
            tree.write("src/a.ts", A_TS, 1);
        }
        tree.init();
        assert_edge(case, tree.label, &tree.graph(), BAR_CALLS_FOO);
        let before = stat_of(tree, "src/a.ts");
        tree.chmod("src/a.ts", 0o000);
        assert_unreadable(tree, "src/a.ts");
        assert_eq!(
            stat_of(tree, "src/a.ts"),
            before,
            "[{case}] the mode change keeps the size and modification time"
        );
    }
    let source = if git {
        PendingSource::GitFastPath
    } else {
        PendingSource::FullInventory
    };
    let modified = changes(&[], &["src/a.ts"], &[]);
    assert_pending(case, &cli, &watch, &modified, source);
    cli.cli_sync();
    watch.watch_sync(&["src/a.ts"]);

    let mut fresh = Tree::new("fresh", &files);
    fresh.chmod("src/a.ts", 0o000);
    fresh.init();
    let error_row = FileStamp::read_failed(DENIED);
    assert_rows(case, &[&fresh, &cli, &watch], "src/a.ts", &error_row);
    assert_converges(case, &fresh, &[&cli, &watch]);
}

#[test]
fn a_file_becomes_unreadable_with_its_stat_unchanged() {
    file_becomes_unreadable("a_file_becomes_unreadable_with_its_stat_unchanged", false);
}

#[test]
fn a_committed_file_becomes_unreadable_with_its_stat_unchanged() {
    file_becomes_unreadable(
        "a_committed_file_becomes_unreadable_with_its_stat_unchanged",
        true,
    );
}

/// `dir` must still list `name` while a stat of the entry is refused: what
/// taking a directory's search bit away leaves.
#[track_caller]
fn assert_listed_but_not_stated(tree: &Tree, dir: &str, name: &str) {
    let listed = fs::read_dir(tree.path(dir))
        .unwrap_or_else(|err| panic!("[{}] list {dir}: {err}", tree.label))
        .map(|entry| entry.expect("a directory entry").file_name())
        .collect::<Vec<_>>();
    assert!(
        listed.iter().any(|entry| entry == name),
        "[{}] {dir} lists {listed:?}, not {name}",
        tree.label
    );
    match fs::metadata(tree.path(dir).join(name)) {
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {}
        other => panic!(
            "[{}] a stat of {dir}/{name} must be refused: {other:?}",
            tree.label
        ),
    }
}

/// An indexed file's directory loses its search bit: the directory still
/// lists the file, but a stat of it is refused as a read is. The inventory
/// counts the file modified, and each sync (the in-process one handed the
/// file's path) records the error row a fresh index records, where a stat
/// that fails for a reason other than absence once removed the row.
#[test]
fn a_directory_loses_its_search_permission() {
    const CASE: &str = "a_directory_loses_its_search_permission";
    if !modes_apply(CASE) {
        return;
    }
    let files = [("src/sub/c.ts", SUB_TS), ("src/uses.ts", USES_SUB)];
    let mut cli = Tree::new("cli", &files);
    let mut watch = Tree::new("watch", &files);
    for tree in [&mut cli, &mut watch] {
        tree.init();
        let call = ("function outer", "calls", "function inner");
        assert_edge(CASE, tree.label, &tree.graph(), call);
        tree.chmod("src/sub", 0o644);
        assert_listed_but_not_stated(tree, "src/sub", "c.ts");
    }
    let modified = changes(&[], &["src/sub/c.ts"], &[]);
    assert_pending(CASE, &cli, &watch, &modified, PendingSource::FullInventory);
    cli.cli_sync();
    watch.watch_sync(&["src/sub/c.ts"]);

    let mut fresh = Tree::new("fresh", &files);
    fresh.chmod("src/sub", 0o644);
    fresh.init();
    let error_row = FileStamp::read_failed(DENIED);
    assert_rows(CASE, &[&fresh, &cli, &watch], "src/sub/c.ts", &error_row);
    assert_converges(CASE, &fresh, &[&cli, &watch]);
}

/// A file over `max_file_size` stops being readable, its stat unchanged. A
/// file over the limit is recorded by its size alone and never opened, so
/// nothing is pending, each sync keeps its row, and a fresh index records
/// the same row whether its read would be denied or not.
#[test]
fn an_oversize_file_that_becomes_unreadable_is_never_opened() {
    const CASE: &str = "an_oversize_file_that_becomes_unreadable_is_never_opened";
    if !modes_apply(CASE) {
        return;
    }
    assert!(BIG_TS.len() > 120 && SMALL_TS.len() <= 120);
    let files = [
        (".codegraph/config.toml", SIZE_LIMIT_CONFIG),
        ("src/big.ts", BIG_TS),
        ("src/small.ts", SMALL_TS),
    ];
    let mut cli = Tree::new("cli", &files);
    let mut watch = Tree::new("watch", &files);
    for tree in [&mut cli, &mut watch] {
        tree.init();
        let before = stat_of(tree, "src/big.ts");
        tree.chmod("src/big.ts", 0o000);
        assert_unreadable(tree, "src/big.ts");
        assert_eq!(
            stat_of(tree, "src/big.ts"),
            before,
            "[{CASE}] the mode change keeps the size and modification time"
        );
    }
    let nothing = PendingChanges::default();
    assert_pending(CASE, &cli, &watch, &nothing, PendingSource::FullInventory);
    cli.cli_sync();
    watch.watch_sync(&["src/big.ts"]);

    let mut fresh = Tree::new("fresh", &files);
    fresh.chmod("src/big.ts", 0o000);
    fresh.init();
    let oversize = format!("File exceeds max size ({} > 120): src/big.ts", BIG_TS.len());
    for tree in [&fresh, &cli, &watch] {
        let row = tree
            .file_row("src/big.ts")
            .unwrap_or_else(|| panic!("[{CASE}] the {} index has no src/big.ts", tree.label));
        assert_eq!(
            (row.size, row.node_count, row.nodes, row.errors),
            (BIG_TS.len() as i64, 0, 0, Some(json!([oversize]))),
            "[{CASE}] the {} index's row of src/big.ts is its size stamp",
            tree.label
        );
    }
    assert_converges(CASE, &fresh, &[&cli, &watch]);
}

/// A module reached through a link, which calls nothing.
const SHARED_TS: &str = "export function shared(): number {\n  return 2;\n}\n";
/// A manifest that declares no framework.
const PLAIN_PACKAGE: &str = "{\"name\":\"app\",\"private\":true,\"dependencies\":{}}\n";
/// [`PLAIN_PACKAGE`] once it declares Express.
const EXPRESS_PACKAGE: &str =
    "{\"name\":\"app\",\"private\":true,\"dependencies\":{\"express\":\"^4.0.0\"}}\n";
/// An Express app, whose route the index holds once the manifest declares
/// Express.
const EXPRESS_SERVER: &str = "const express = require('express');\nconst app = express();\napp.get('/health', health);\nfunction health(req, res) {}\n";
/// The edge of [`EXPRESS_SERVER`]'s route.
const HEALTH_ROUTE: (&str, &str, &str) = (
    "route server/app.js::GET:/health",
    "references",
    "function health",
);

/// What a case's link names, in the directory beside the project
/// ([`Tree::outside_root`]).
#[derive(Clone, Copy)]
enum Linked {
    /// `src/link.ts`, a link to the file `priv/shared.ts`.
    File,
    /// `src/lib`, a link to the directory `priv/lib`, whose `shared.ts` the
    /// index holds as `src/lib/shared.ts`.
    Dir,
}

impl Linked {
    /// The link, in the project.
    fn link(self) -> &'static str {
        match self {
            Self::File => "src/link.ts",
            Self::Dir => "src/lib",
        }
    }

    /// What the link names.
    fn target(self) -> &'static str {
        match self {
            Self::File => "priv/shared.ts",
            Self::Dir => "priv/lib",
        }
    }

    /// The source file the link reaches.
    fn target_file(self) -> &'static str {
        match self {
            Self::File => "priv/shared.ts",
            Self::Dir => "priv/lib/shared.ts",
        }
    }

    /// The stored path of the file the index holds through the link.
    fn stored(self) -> &'static str {
        match self {
            Self::File => "src/link.ts",
            Self::Dir => "src/lib/shared.ts",
        }
    }
}

/// The mode change a case makes once the file behind its link is indexed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lock {
    /// `priv`, which holds what the link names, loses its search bit: the
    /// link can be looked up, what it names cannot.
    TargetsDirectory,
    /// `src`, which holds the link, loses its search bit: `src` still lists
    /// the link, but neither the link nor what it names can be looked up.
    LinksDirectory,
    /// The linked directory `priv/lib` loses every permission: it can be
    /// looked up, but not listed.
    LinkedDirectoryUnlisted,
    /// The linked directory `priv/lib` loses its search bit: it is listed,
    /// but nothing in it can be looked up. The link is still followed.
    LinkedDirectoryUnsearched,
}

/// How the `watch` tree's sync comes to the file behind the link.
#[derive(Clone, Copy, PartialEq)]
enum Reach {
    /// The manifest comes to declare Express: the sync is handed
    /// `package.json`, and the framework change has it extract every stored
    /// file again.
    FrameworkChange,
    /// The sync is handed the paths whose state the mode change changed.
    Handed,
    /// The link appears once the index is built and the sync is handed its
    /// path, so no full build records it; after the mode change the sync is
    /// handed the path again.
    HandedNewLink,
}

/// Applies `lock` to `tree` and checks what it is for: a stat of the file
/// behind the link is refused, and the link is refused as `lock` says.
#[track_caller]
fn lock_link(tree: &mut Tree, linked: Linked, lock: Lock) {
    match lock {
        Lock::TargetsDirectory => tree.chmod_path(tree.outside("priv"), 0o644),
        Lock::LinksDirectory => tree.chmod("src", 0o644),
        Lock::LinkedDirectoryUnlisted => tree.chmod_path(tree.outside("priv/lib"), 0o000),
        Lock::LinkedDirectoryUnsearched => tree.chmod_path(tree.outside("priv/lib"), 0o644),
    }
    let denied = |result: &io::Result<fs::Metadata>| {
        result
            .as_ref()
            .is_err_and(|err| err.kind() == io::ErrorKind::PermissionDenied)
    };
    let stored = linked.stored();
    let stat = fs::metadata(tree.path(stored));
    assert!(
        denied(&stat),
        "[{}] a stat of {stored} must be refused under {lock:?}: {stat:?}",
        tree.label
    );
    let link = tree.path(linked.link());
    match lock {
        Lock::TargetsDirectory => {
            let own = fs::symlink_metadata(&link);
            assert!(
                own.as_ref()
                    .is_ok_and(|metadata| metadata.file_type().is_symlink()),
                "[{}] the link itself must still be looked up under {lock:?}: {own:?}",
                tree.label
            );
        }
        Lock::LinksDirectory => {
            let name = linked.link().rsplit('/').next().expect("a link name");
            assert_listed_but_not_stated(tree, "src", name);
            let own = fs::symlink_metadata(&link);
            assert!(
                denied(&own),
                "[{}] a lookup of the link itself must be refused under {lock:?}: {own:?}",
                tree.label
            );
        }
        Lock::LinkedDirectoryUnlisted => {
            let target = fs::metadata(&link);
            assert!(
                target.as_ref().is_ok_and(fs::Metadata::is_dir),
                "[{}] the linked directory must still be looked up under {lock:?}: {target:?}",
                tree.label
            );
            match fs::read_dir(&link) {
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {}
                other => panic!(
                    "[{}] a listing of the linked directory must be refused under {lock:?}: \
                     {other:?}",
                    tree.label
                ),
            }
        }
        Lock::LinkedDirectoryUnsearched => {
            assert_listed_but_not_stated(tree, linked.link(), "shared.ts");
        }
    }
}

/// A file the index holds through a link stops being reachable as `lock`
/// says: a stat of it is refused, as one in a directory without its search
/// bit is, but the scan passes by a file link it cannot stat and a directory
/// link it cannot list, so a fresh index has no row for it. Each sync (the
/// in-process one reaching the file as `reach` says) removes its row, while a
/// regular file the same mode change makes unreadable keeps its error row.
/// Under [`Lock::LinkedDirectoryUnsearched`] the link is still followed, and
/// every index records the file behind it with its error row.
fn link_cannot_be_followed(case: &str, linked: Linked, lock: Lock, reach: Reach) {
    if !modes_apply(case) {
        return;
    }
    let files = [
        ("package.json", PLAIN_PACKAGE),
        ("server/app.js", EXPRESS_SERVER),
        ("src/a.ts", A_TS),
    ];
    let stored = linked.stored();
    let mut cli = Tree::new("cli", &files);
    let mut watch = Tree::new("watch", &files);
    for tree in [&cli, &watch] {
        tree.write_outside(linked.target_file(), SHARED_TS);
        if reach != Reach::HandedNewLink {
            tree.link(linked.link(), &tree.outside(linked.target()));
        }
        tree.init();
    }
    if reach == Reach::HandedNewLink {
        for tree in [&cli, &watch] {
            tree.link(linked.link(), &tree.outside(linked.target()));
        }
        cli.cli_sync();
        watch.watch_sync(&[stored]);
    }
    for tree in [&mut cli, &mut watch] {
        let row = tree.file_row(stored);
        assert!(
            row.as_ref().is_some_and(|row| row.nodes > 0),
            "[{case}] the {} index holds {stored} through the link: {row:?}",
            tree.label
        );
        lock_link(tree, linked, lock);
        if reach == Reach::FrameworkChange {
            tree.write("package.json", EXPRESS_PACKAGE, 1);
        }
    }
    let followed = lock == Lock::LinkedDirectoryUnsearched;
    let mut modified = Vec::new();
    if lock == Lock::LinksDirectory {
        modified.push("src/a.ts");
    }
    if followed {
        modified.push(stored);
    }
    let removed: &[&str] = if followed { &[] } else { &[stored] };
    let pending = changes(&[], &modified, removed);
    assert_pending(case, &cli, &watch, &pending, PendingSource::FullInventory);
    cli.cli_sync();
    match reach {
        Reach::FrameworkChange => watch.watch_sync(&["package.json"]),
        Reach::Handed | Reach::HandedNewLink if lock == Lock::LinksDirectory => {
            watch.watch_sync(&["src/a.ts", stored]);
        }
        Reach::Handed | Reach::HandedNewLink => watch.watch_sync(&[stored]),
    }

    let package = if reach == Reach::FrameworkChange {
        EXPRESS_PACKAGE
    } else {
        PLAIN_PACKAGE
    };
    let mut fresh = Tree::new(
        "fresh",
        &[
            ("package.json", package),
            ("server/app.js", EXPRESS_SERVER),
            ("src/a.ts", A_TS),
        ],
    );
    fresh.write_outside(linked.target_file(), SHARED_TS);
    fresh.link(linked.link(), &fresh.outside(linked.target()));
    lock_link(&mut fresh, linked, lock);
    fresh.init();
    let error_row = FileStamp::read_failed(DENIED);
    for tree in [&fresh, &cli, &watch] {
        let row = tree.file_row(stored);
        if followed {
            assert_eq!(
                row.as_ref(),
                Some(&error_row),
                "[{case}] the {} index's row of {stored}, behind a link still followed",
                tree.label
            );
        } else {
            assert_eq!(
                row, None,
                "[{case}] the {} index's row of {stored}, behind a link the scan cannot follow",
                tree.label
            );
        }
    }
    if lock == Lock::LinksDirectory {
        assert_rows(case, &[&fresh, &cli, &watch], "src/a.ts", &error_row);
    }
    if reach == Reach::FrameworkChange {
        assert_edge(case, "fresh", &fresh.graph(), HEALTH_ROUTE);
    }
    assert_converges(case, &fresh, &[&cli, &watch]);
}

#[test]
fn a_link_whose_target_cannot_be_looked_up_leaves_on_a_framework_change() {
    link_cannot_be_followed(
        "a_link_whose_target_cannot_be_looked_up_leaves_on_a_framework_change",
        Linked::File,
        Lock::TargetsDirectory,
        Reach::FrameworkChange,
    );
}

#[test]
fn a_link_in_a_directory_without_its_search_bit_leaves_on_a_framework_change() {
    link_cannot_be_followed(
        "a_link_in_a_directory_without_its_search_bit_leaves_on_a_framework_change",
        Linked::File,
        Lock::LinksDirectory,
        Reach::FrameworkChange,
    );
}

#[test]
fn a_link_no_full_build_recorded_leaves_once_its_target_cannot_be_looked_up() {
    link_cannot_be_followed(
        "a_link_no_full_build_recorded_leaves_once_its_target_cannot_be_looked_up",
        Linked::File,
        Lock::TargetsDirectory,
        Reach::HandedNewLink,
    );
}

#[test]
fn a_link_in_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync() {
    link_cannot_be_followed(
        "a_link_in_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync",
        Linked::File,
        Lock::LinksDirectory,
        Reach::Handed,
    );
}

#[test]
fn a_file_behind_a_directory_link_whose_target_cannot_be_looked_up_leaves() {
    link_cannot_be_followed(
        "a_file_behind_a_directory_link_whose_target_cannot_be_looked_up_leaves",
        Linked::Dir,
        Lock::TargetsDirectory,
        Reach::Handed,
    );
}

#[test]
fn a_file_behind_a_directory_link_whose_target_cannot_be_looked_up_leaves_on_a_framework_change() {
    link_cannot_be_followed(
        "a_file_behind_a_directory_link_whose_target_cannot_be_looked_up_leaves_on_a_framework_change",
        Linked::Dir,
        Lock::TargetsDirectory,
        Reach::FrameworkChange,
    );
}

#[test]
fn a_file_behind_a_directory_link_in_a_directory_without_its_search_bit_leaves() {
    link_cannot_be_followed(
        "a_file_behind_a_directory_link_in_a_directory_without_its_search_bit_leaves",
        Linked::Dir,
        Lock::LinksDirectory,
        Reach::Handed,
    );
}

#[test]
fn a_file_behind_a_directory_link_that_cannot_be_listed_leaves() {
    link_cannot_be_followed(
        "a_file_behind_a_directory_link_that_cannot_be_listed_leaves",
        Linked::Dir,
        Lock::LinkedDirectoryUnlisted,
        Reach::Handed,
    );
}

#[test]
fn a_file_behind_a_directory_link_still_followed_keeps_its_error_row() {
    link_cannot_be_followed(
        "a_file_behind_a_directory_link_still_followed_keeps_its_error_row",
        Linked::Dir,
        Lock::LinkedDirectoryUnsearched,
        Reach::FrameworkChange,
    );
}

/// Whether the record of the links `tree`'s index was built through names
/// `relative` as a link of `kind`, `"file"` or `"dir"`.
fn records_a_link(tree: &Tree, relative: &str, kind: &str) -> bool {
    support::project_metadata_with_prefix(&tree.db(), "followed_links")
        .into_iter()
        .filter(|(key, _)| key == "followed_links")
        .filter_map(|(_, value)| serde_json::from_str::<Value>(&value).ok())
        .any(|record| {
            record.as_array().is_some_and(|links| {
                links
                    .iter()
                    .any(|link| link[0] == relative && link[2] == kind)
            })
        })
}

/// A file link the last full build followed, and so recorded, leaves its
/// directory, which then loses its search bit: a stat of the link's path is
/// refused, and so is a lookup of the entry itself, as for any name in that
/// directory. With `replacement`, a regular file of the same name takes the
/// link's place first. The directory lists it as a regular file, so the scan
/// admits it and a fresh index records its error row, as it does for
/// `src/a.ts` beside it; so does each sync (the in-process one reaching the
/// file as `reach` says), though the record still names the path as a link.
/// Without one, the directory no longer lists the name: a fresh index has no
/// row for it, and each sync removes the link's row.
fn recorded_link_leaves(case: &str, replacement: Option<&str>, reach: Reach) {
    if !modes_apply(case) {
        return;
    }
    let files = [
        ("package.json", PLAIN_PACKAGE),
        ("server/app.js", EXPRESS_SERVER),
        ("src/a.ts", A_TS),
    ];
    let linked = Linked::File;
    let stored = linked.stored();
    let name = linked.link().rsplit('/').next().expect("a link name");
    let mut cli = Tree::new("cli", &files);
    let mut watch = Tree::new("watch", &files);
    for tree in [&cli, &watch] {
        tree.write_outside(linked.target_file(), SHARED_TS);
        tree.link(linked.link(), &tree.outside(linked.target()));
        tree.init();
    }
    for tree in [&mut cli, &mut watch] {
        let row = tree.file_row(stored);
        assert!(
            row.as_ref().is_some_and(|row| row.nodes > 0),
            "[{case}] the {} index holds {stored} through the link: {row:?}",
            tree.label
        );
        assert!(
            records_a_link(tree, stored, "file"),
            "[{case}] the {} index records {stored} as a file link",
            tree.label
        );
        let link = tree.path(linked.link());
        fs::remove_file(&link).unwrap_or_else(|err| panic!("remove {}: {err}", link.display()));
        if let Some(contents) = replacement {
            tree.write(stored, contents, 1);
        }
        tree.chmod("src", 0o644);
        let listed = fs::read_dir(tree.path("src"))
            .unwrap_or_else(|err| panic!("[{}] list src: {err}", tree.label))
            .any(|entry| entry.is_ok_and(|entry| entry.file_name() == name));
        assert_eq!(
            listed,
            replacement.is_some(),
            "[{case}] whether the {} tree's src lists {name}",
            tree.label
        );
        for (what, result) in [
            ("stat", fs::metadata(&link)),
            ("lookup", fs::symlink_metadata(&link)),
        ] {
            assert!(
                result
                    .as_ref()
                    .is_err_and(|err| err.kind() == io::ErrorKind::PermissionDenied),
                "[{case}] the {} tree's {what} of {stored} must be refused: {result:?}",
                tree.label
            );
        }
        if reach == Reach::FrameworkChange {
            tree.write("package.json", EXPRESS_PACKAGE, 1);
        }
    }
    let pending = if replacement.is_some() {
        changes(&[], &["src/a.ts", stored], &[])
    } else {
        changes(&[], &["src/a.ts"], &[stored])
    };
    assert_pending(case, &cli, &watch, &pending, PendingSource::FullInventory);
    cli.cli_sync();
    match reach {
        Reach::FrameworkChange => watch.watch_sync(&["package.json"]),
        Reach::Handed => watch.watch_sync(&["src/a.ts", stored]),
        Reach::HandedNewLink => unreachable!("[{case}] the link is a recorded one"),
    }

    let package = if reach == Reach::FrameworkChange {
        EXPRESS_PACKAGE
    } else {
        PLAIN_PACKAGE
    };
    let mut fresh = Tree::new(
        "fresh",
        &[
            ("package.json", package),
            ("server/app.js", EXPRESS_SERVER),
            ("src/a.ts", A_TS),
        ],
    );
    if let Some(contents) = replacement {
        fresh.write(stored, contents, 1);
    }
    fresh.chmod("src", 0o644);
    fresh.init();
    let error_row = FileStamp::read_failed(DENIED);
    assert_rows(case, &[&fresh], "src/a.ts", &error_row);
    if replacement.is_some() {
        assert_rows(case, &[&fresh], stored, &error_row);
    } else {
        assert_eq!(
            fresh.file_row(stored),
            None,
            "[{case}] the fresh index's row of {stored}"
        );
    }
    if reach == Reach::FrameworkChange {
        assert_edge(case, "fresh", &fresh.graph(), HEALTH_ROUTE);
    }
    assert_converges(case, &fresh, &[&cli, &watch]);
}

#[test]
fn a_file_that_replaced_a_recorded_link_gets_its_error_row_on_a_framework_change() {
    recorded_link_leaves(
        "a_file_that_replaced_a_recorded_link_gets_its_error_row_on_a_framework_change",
        Some(SHARED_TS),
        Reach::FrameworkChange,
    );
}

#[test]
fn a_file_that_replaced_a_recorded_link_gets_its_error_row_when_handed_to_a_sync() {
    recorded_link_leaves(
        "a_file_that_replaced_a_recorded_link_gets_its_error_row_when_handed_to_a_sync",
        Some(SHARED_TS),
        Reach::Handed,
    );
}

#[test]
fn a_recorded_link_gone_from_a_directory_without_its_search_bit_leaves() {
    recorded_link_leaves(
        "a_recorded_link_gone_from_a_directory_without_its_search_bit_leaves",
        None,
        Reach::Handed,
    );
}

/// The path the replacement cases replace.
const REPLACED: &str = "src/x.ts";

/// What takes the place of [`REPLACED`] before `src` loses its search bit.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Replacement {
    /// A link to the file `priv/shared.ts` beside the project.
    FileLink,
    /// A FIFO.
    Fifo,
    /// Nothing: the path is removed.
    Nothing,
}

impl Replacement {
    /// Puts the replacement at [`REPLACED`] in `tree`, where nothing is.
    #[track_caller]
    fn make(self, tree: &Tree) {
        match self {
            Self::FileLink => tree.link(REPLACED, &tree.outside("priv/shared.ts")),
            Self::Fifo => make_fifo(&tree.path(REPLACED)),
            Self::Nothing => {}
        }
    }

    /// Whether `kind`, the type a listing gives an entry, is the
    /// replacement's.
    fn listed_as(self, kind: fs::FileType) -> bool {
        use std::os::unix::fs::FileTypeExt as _;
        match self {
            Self::FileLink => kind.is_symlink(),
            Self::Fifo => kind.is_fifo(),
            Self::Nothing => false,
        }
    }
}

/// Makes `path` a FIFO.
#[track_caller]
fn make_fifo(path: &Path) {
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .expect("a path without a NUL byte");
    // SAFETY: mkfifo(3) with a NUL-terminated path that outlives the call.
    let made = unsafe { libc::mkfifo(name.as_ptr(), 0o644) };
    assert_eq!(
        made,
        0,
        "mkfifo {}: {}",
        path.display(),
        io::Error::last_os_error()
    );
}

/// The type `dir` of `tree` lists `name` with; `None` when it lists no such
/// name.
#[track_caller]
fn listed_type(tree: &Tree, dir: &str, name: &str) -> Option<fs::FileType> {
    fs::read_dir(tree.path(dir))
        .unwrap_or_else(|err| panic!("[{}] list {dir}: {err}", tree.label))
        .map(|entry| entry.expect("a directory entry"))
        .find(|entry| entry.file_name() == name)
        .map(|entry| entry.file_type().expect("the type the listing gives"))
}

/// A stat and a lookup of `relative` in `tree` must both be refused: what
/// taking the search bit of a directory above it away leaves.
#[track_caller]
fn assert_stat_and_lookup_refused(case: &str, tree: &Tree, relative: &str) {
    let path = tree.path(relative);
    for (what, result) in [
        ("stat", fs::metadata(&path)),
        ("lookup", fs::symlink_metadata(&path)),
    ] {
        assert!(
            result
                .as_ref()
                .is_err_and(|err| err.kind() == io::ErrorKind::PermissionDenied),
            "[{case}] the {} tree's {what} of {relative} must be refused: {result:?}",
            tree.label
        );
    }
}

/// `src` must list [`REPLACED`] as `replacement`, or not at all for
/// [`Replacement::Nothing`], while it refuses a stat and a lookup of it.
#[track_caller]
fn assert_src_lists(case: &str, tree: &Tree, replacement: Replacement) {
    let name = REPLACED.rsplit('/').next().expect("a file name");
    match listed_type(tree, "src", name) {
        Some(kind) => assert!(
            replacement.listed_as(kind),
            "[{case}] the {} tree's src lists {name} as {kind:?}, not as {replacement:?}",
            tree.label
        ),
        None => assert_eq!(
            replacement,
            Replacement::Nothing,
            "[{case}] the {} tree's src no longer lists {name}",
            tree.label
        ),
    }
    assert_stat_and_lookup_refused(case, tree, REPLACED);
}

/// [`REPLACED`], a regular file or, with `recorded_link`, a file link the
/// full build followed and recorded, gives way to `replacement`, and `src`
/// then loses its search bit: `src` lists what took the path's place with
/// its type, or no longer lists the name, and refuses a lookup of it. The
/// scan goes by the listing and admits no file at the path, so a fresh index
/// has no row for it, while `src/a.ts` beside it, a regular file, has its
/// error row. So must each sync (the in-process one reaching the path as
/// `reach` says), whether the record names the path as a link, as one that
/// is gone, or not at all.
fn replaced_in_a_directory_without_its_search_bit(
    case: &str,
    recorded_link: bool,
    replacement: Replacement,
    reach: Reach,
) {
    if !modes_apply(case) {
        return;
    }
    let mut files = vec![
        ("package.json", PLAIN_PACKAGE),
        ("server/app.js", EXPRESS_SERVER),
        ("src/a.ts", A_TS),
    ];
    if !recorded_link {
        files.push((REPLACED, SHARED_TS));
    }
    let mut cli = Tree::new("cli", &files);
    let mut watch = Tree::new("watch", &files);
    for tree in [&cli, &watch] {
        tree.write_outside("priv/shared.ts", SHARED_TS);
        if recorded_link {
            tree.link(REPLACED, &tree.outside("priv/shared.ts"));
        }
        tree.init();
        let row = tree.file_row(REPLACED);
        assert!(
            row.as_ref().is_some_and(|row| row.nodes > 0),
            "[{case}] the {} index holds {REPLACED}: {row:?}",
            tree.label
        );
        assert_eq!(
            records_a_link(tree, REPLACED, "file"),
            recorded_link,
            "[{case}] whether the {} index records {REPLACED} as a file link",
            tree.label
        );
    }
    for tree in [&mut cli, &mut watch] {
        let path = tree.path(REPLACED);
        fs::remove_file(&path).unwrap_or_else(|err| panic!("remove {}: {err}", path.display()));
        replacement.make(tree);
        tree.chmod("src", 0o644);
        assert_src_lists(case, tree, replacement);
        if reach == Reach::FrameworkChange {
            tree.write("package.json", EXPRESS_PACKAGE, 1);
        }
    }
    let pending = changes(&[], &["src/a.ts"], &[REPLACED]);
    assert_pending(case, &cli, &watch, &pending, PendingSource::FullInventory);
    cli.cli_sync();
    match reach {
        Reach::FrameworkChange => watch.watch_sync(&["package.json"]),
        Reach::Handed => watch.watch_sync(&["src/a.ts", REPLACED]),
        Reach::HandedNewLink => unreachable!("[{case}] the full build indexed the path"),
    }

    let package = if reach == Reach::FrameworkChange {
        EXPRESS_PACKAGE
    } else {
        PLAIN_PACKAGE
    };
    let mut fresh = Tree::new(
        "fresh",
        &[
            ("package.json", package),
            ("server/app.js", EXPRESS_SERVER),
            ("src/a.ts", A_TS),
        ],
    );
    fresh.write_outside("priv/shared.ts", SHARED_TS);
    replacement.make(&fresh);
    fresh.chmod("src", 0o644);
    fresh.init();
    assert_rows(case, &[&fresh], "src/a.ts", &FileStamp::read_failed(DENIED));
    assert_eq!(
        fresh.file_row(REPLACED),
        None,
        "[{case}] the fresh index's row of {REPLACED}"
    );
    if reach == Reach::FrameworkChange {
        assert_edge(case, "fresh", &fresh.graph(), HEALTH_ROUTE);
    }
    assert_converges(case, &fresh, &[&cli, &watch]);
}

#[test]
fn a_file_replaced_by_a_link_in_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync() {
    replaced_in_a_directory_without_its_search_bit(
        "a_file_replaced_by_a_link_in_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync",
        false,
        Replacement::FileLink,
        Reach::Handed,
    );
}

#[test]
fn a_file_replaced_by_a_link_in_a_directory_without_its_search_bit_leaves_on_a_framework_change() {
    replaced_in_a_directory_without_its_search_bit(
        "a_file_replaced_by_a_link_in_a_directory_without_its_search_bit_leaves_on_a_framework_change",
        false,
        Replacement::FileLink,
        Reach::FrameworkChange,
    );
}

#[test]
fn a_file_removed_from_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync() {
    replaced_in_a_directory_without_its_search_bit(
        "a_file_removed_from_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync",
        false,
        Replacement::Nothing,
        Reach::Handed,
    );
}

#[test]
fn a_file_removed_from_a_directory_without_its_search_bit_leaves_on_a_framework_change() {
    replaced_in_a_directory_without_its_search_bit(
        "a_file_removed_from_a_directory_without_its_search_bit_leaves_on_a_framework_change",
        false,
        Replacement::Nothing,
        Reach::FrameworkChange,
    );
}

#[test]
fn a_file_replaced_by_a_fifo_in_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync() {
    replaced_in_a_directory_without_its_search_bit(
        "a_file_replaced_by_a_fifo_in_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync",
        false,
        Replacement::Fifo,
        Reach::Handed,
    );
}

#[test]
fn a_recorded_link_replaced_by_a_fifo_in_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync()
 {
    replaced_in_a_directory_without_its_search_bit(
        "a_recorded_link_replaced_by_a_fifo_in_a_directory_without_its_search_bit_leaves_when_handed_to_a_sync",
        true,
        Replacement::Fifo,
        Reach::Handed,
    );
}

#[test]
fn a_recorded_link_replaced_by_a_fifo_in_a_directory_without_its_search_bit_leaves_on_a_framework_change()
 {
    replaced_in_a_directory_without_its_search_bit(
        "a_recorded_link_replaced_by_a_fifo_in_a_directory_without_its_search_bit_leaves_on_a_framework_change",
        true,
        Replacement::Fifo,
        Reach::FrameworkChange,
    );
}

/// `src/lib`, a directory link the full build followed and recorded (to
/// `priv/lib`, whose `shared.ts` the index holds as `src/lib/shared.ts`),
/// gives way to a regular file named `lib`, and `src` then loses its search
/// bit: `src` lists `lib` as a regular file, so no directory holds
/// `src/lib/shared.ts` any more, though a stat of it is refused rather than
/// told it names no directory. A fresh index has no row for it and an error
/// row for `src/a.ts`; so must each sync (the in-process one reaching the
/// path as `reach` says), though the record still names `src/lib` as a link.
fn recorded_directory_link_replaced_by_a_file(case: &str, reach: Reach) {
    if !modes_apply(case) {
        return;
    }
    let files = [
        ("package.json", PLAIN_PACKAGE),
        ("server/app.js", EXPRESS_SERVER),
        ("src/a.ts", A_TS),
    ];
    let linked = Linked::Dir;
    let stored = linked.stored();
    let mut cli = Tree::new("cli", &files);
    let mut watch = Tree::new("watch", &files);
    for tree in [&cli, &watch] {
        tree.write_outside(linked.target_file(), SHARED_TS);
        tree.link(linked.link(), &tree.outside(linked.target()));
        tree.init();
        let row = tree.file_row(stored);
        assert!(
            row.as_ref().is_some_and(|row| row.nodes > 0),
            "[{case}] the {} index holds {stored} through the link: {row:?}",
            tree.label
        );
        assert!(
            records_a_link(tree, linked.link(), "dir"),
            "[{case}] the {} index records {} as a directory link",
            tree.label,
            linked.link()
        );
    }
    for tree in [&mut cli, &mut watch] {
        let link = tree.path(linked.link());
        fs::remove_file(&link).unwrap_or_else(|err| panic!("remove {}: {err}", link.display()));
        tree.write(linked.link(), "not a directory\n", 1);
        tree.chmod("src", 0o644);
        let name = linked.link().rsplit('/').next().expect("a link name");
        let listed = listed_type(tree, "src", name);
        assert!(
            listed.is_some_and(|kind| kind.is_file()),
            "[{case}] the {} tree's src lists {name} as a regular file: {listed:?}",
            tree.label
        );
        assert_stat_and_lookup_refused(case, tree, stored);
        if reach == Reach::FrameworkChange {
            tree.write("package.json", EXPRESS_PACKAGE, 1);
        }
    }
    let pending = changes(&[], &["src/a.ts"], &[stored]);
    assert_pending(case, &cli, &watch, &pending, PendingSource::FullInventory);
    cli.cli_sync();
    match reach {
        Reach::FrameworkChange => watch.watch_sync(&["package.json"]),
        Reach::Handed => watch.watch_sync(&["src/a.ts", stored]),
        Reach::HandedNewLink => unreachable!("[{case}] the link is a recorded one"),
    }

    let package = if reach == Reach::FrameworkChange {
        EXPRESS_PACKAGE
    } else {
        PLAIN_PACKAGE
    };
    let mut fresh = Tree::new(
        "fresh",
        &[
            ("package.json", package),
            ("server/app.js", EXPRESS_SERVER),
            ("src/a.ts", A_TS),
        ],
    );
    fresh.write(linked.link(), "not a directory\n", 1);
    fresh.chmod("src", 0o644);
    fresh.init();
    assert_rows(case, &[&fresh], "src/a.ts", &FileStamp::read_failed(DENIED));
    assert_eq!(
        fresh.file_row(stored),
        None,
        "[{case}] the fresh index's row of {stored}"
    );
    if reach == Reach::FrameworkChange {
        assert_edge(case, "fresh", &fresh.graph(), HEALTH_ROUTE);
    }
    assert_converges(case, &fresh, &[&cli, &watch]);
}

#[test]
fn a_file_behind_a_recorded_directory_link_replaced_by_a_file_leaves_when_handed_to_a_sync() {
    recorded_directory_link_replaced_by_a_file(
        "a_file_behind_a_recorded_directory_link_replaced_by_a_file_leaves_when_handed_to_a_sync",
        Reach::Handed,
    );
}

#[test]
fn a_file_behind_a_recorded_directory_link_replaced_by_a_file_leaves_on_a_framework_change() {
    recorded_directory_link_replaced_by_a_file(
        "a_file_behind_a_recorded_directory_link_replaced_by_a_file_leaves_on_a_framework_change",
        Reach::FrameworkChange,
    );
}

/// How long a live watcher may take to report an edit on a loaded runner.
#[cfg(target_os = "linux")]
const REPORTED_WITHIN: Duration = Duration::from_secs(60);

/// Waits until a sync of the live watcher whose completed syncs `synced`
/// collects the trigger paths of has handled `relative`.
#[cfg(target_os = "linux")]
#[track_caller]
fn wait_for_a_sync_of(case: &str, synced: &std::sync::Mutex<Vec<String>>, relative: &str) {
    let deadline = Instant::now() + REPORTED_WITHIN;
    while !synced
        .lock()
        .expect("the trigger paths")
        .iter()
        .any(|path| path == relative)
    {
        assert!(
            Instant::now() < deadline,
            "[{case}] no sync of the live watcher handled {relative} within {REPORTED_WITHIN:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A live watcher (`codegraph_watch::ProjectWatcher` on inotify) sees the
/// indexed regular file [`REPLACED`] give way to a file link and `src` lose
/// its search bit in one burst. Reading the links again finds them as they
/// were, since the scan cannot follow the new link, so no relink is owed; but
/// `src`'s mode change runs the full reconcile a watched directory's mode
/// change runs. That sync must remove the path's row: `src` lists the path as
/// a link, and a fresh index of the same disk state has no row for it. The
/// sync handed the path alone is the `Handed` case of
/// [`replaced_in_a_directory_without_its_search_bit`].
#[cfg(target_os = "linux")]
#[test]
#[allow(clippy::field_reassign_with_default)] // WatchOptions has private test hooks.
fn a_file_a_live_watcher_sees_replaced_by_a_link_in_a_directory_without_its_search_bit_leaves() {
    use std::sync::{Arc, Mutex};

    use codegraph_watch::{ProjectWatcher, WatchOptions};

    const CASE: &str = "a_file_a_live_watcher_sees_replaced_by_a_link_in_a_directory_without_its_search_bit_leaves";
    const CANARY: &str = "canary.ts";
    if !modes_apply(CASE) {
        return;
    }
    let files = [
        ("package.json", PLAIN_PACKAGE),
        ("server/app.js", EXPRESS_SERVER),
        (REPLACED, SHARED_TS),
    ];
    let mut watch = Tree::new("watch", &files);
    watch.write_outside("priv/shared.ts", SHARED_TS);
    watch.init();
    let row = watch.file_row(REPLACED);
    assert!(
        row.as_ref().is_some_and(|row| row.nodes > 0),
        "[{CASE}] the watch index holds {REPLACED}: {row:?}"
    );

    let synced = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&synced);
    let mut options = WatchOptions::default();
    options.debounce = Duration::from_millis(200);
    // No periodic full reconcile: the case is the sync the events start.
    options.drift_sentinel = None;
    options.on_sync_complete = Some(Arc::new(move |outcome| {
        sink.lock()
            .expect("the trigger paths")
            .extend(outcome.trigger_paths);
    }));
    let watcher = ProjectWatcher::start(&watch.root, options)
        .expect("start the watcher")
        .expect("watching is enabled for a temporary project");
    // The backend is reporting once a canary edit reaches a sync.
    let deadline = Instant::now() + REPORTED_WITHIN;
    let mut canary = String::new();
    for round in 1.. {
        canary = format!("export const canary = {round};\n");
        watch.write(CANARY, &canary, round);
        std::thread::sleep(Duration::from_millis(250));
        if synced
            .lock()
            .expect("the trigger paths")
            .iter()
            .any(|path| path == CANARY)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "[{CASE}] the live watcher never reported the canary edit"
        );
    }
    synced.lock().expect("the trigger paths").clear();

    let path = watch.path(REPLACED);
    fs::remove_file(&path).unwrap_or_else(|err| panic!("remove {}: {err}", path.display()));
    Replacement::FileLink.make(&watch);
    watch.chmod("src", 0o644);
    wait_for_a_sync_of(CASE, &synced, REPLACED);
    watcher.stop();
    assert_src_lists(CASE, &watch, Replacement::FileLink);

    let mut fresh = Tree::new(
        "fresh",
        &[
            ("package.json", PLAIN_PACKAGE),
            ("server/app.js", EXPRESS_SERVER),
            (CANARY, canary.as_str()),
        ],
    );
    fs::create_dir(fresh.path("src")).expect("create the fresh tree's src");
    fresh.write_outside("priv/shared.ts", SHARED_TS);
    Replacement::FileLink.make(&fresh);
    fresh.chmod("src", 0o644);
    fresh.init();
    assert_eq!(
        fresh.file_row(REPLACED),
        None,
        "[{CASE}] the fresh index's row of {REPLACED}"
    );
    assert_converges(CASE, &fresh, &[&watch]);
}

/// `src` loses its search bit, so `src/sub`, which `src` still lists as a
/// directory, can no longer be listed: neither its regular file `c.ts` nor
/// its file link `link.ts`, which the full build followed and recorded, can
/// be told by the type a listing gives. No scan can list `src/sub` either,
/// so `init` fails on that disk state and no fresh index compares. The
/// in-process sync handed both paths goes by the record of the links the
/// full build followed instead: it removes the link's row, and records the
/// regular file's error row.
#[test]
fn a_directory_that_cannot_be_listed_leaves_the_record_to_tell_its_links() {
    const CASE: &str = "a_directory_that_cannot_be_listed_leaves_the_record_to_tell_its_links";
    const LINK: &str = "src/sub/link.ts";
    if !modes_apply(CASE) {
        return;
    }
    let files = [("src/sub/c.ts", SUB_TS)];
    let mut watch = Tree::new("watch", &files);
    let mut fresh = Tree::new("fresh", &files);
    for tree in [&mut watch, &mut fresh] {
        tree.write_outside("priv/shared.ts", SHARED_TS);
        tree.link(LINK, &tree.outside("priv/shared.ts"));
    }
    watch.init();
    for stored in ["src/sub/c.ts", LINK] {
        let row = watch.file_row(stored);
        assert!(
            row.as_ref().is_some_and(|row| row.nodes > 0),
            "[{CASE}] the watch index holds {stored}: {row:?}"
        );
    }
    assert!(
        records_a_link(&watch, LINK, "file"),
        "[{CASE}] the watch index records {LINK} as a file link"
    );
    for tree in [&mut watch, &mut fresh] {
        tree.chmod("src", 0o644);
        let listed = listed_type(tree, "src", "sub");
        assert!(
            listed.is_some_and(|kind| kind.is_dir()),
            "[{CASE}] the {} tree's src lists sub as a directory: {listed:?}",
            tree.label
        );
        match fs::read_dir(tree.path("src/sub")) {
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {}
            other => panic!(
                "[{CASE}] a listing of the {} tree's src/sub must be refused: {other:?}",
                tree.label
            ),
        }
        assert_stat_and_lookup_refused(CASE, tree, "src/sub/c.ts");
        assert_stat_and_lookup_refused(CASE, tree, LINK);
    }
    let init = Command::new(support::bin())
        .args([OsStr::new("init"), fresh.root.as_os_str()])
        .current_dir(&fresh.root)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1")
        .output()
        .expect("run codegraph init");
    let stderr = String::from_utf8_lossy(&init.stderr);
    assert!(
        !init.status.success() && stderr.contains("read dir"),
        "[{CASE}] init of a tree whose src/sub cannot be listed must fail to list it: {}\n{stderr}",
        init.status
    );

    watch.watch_sync(&["src/sub/c.ts", LINK]);
    assert_rows(
        CASE,
        &[&watch],
        "src/sub/c.ts",
        &FileStamp::read_failed(DENIED),
    );
    assert_eq!(
        watch.file_row(LINK),
        None,
        "[{CASE}] the watch index's row of {LINK}, which the record names as a link"
    );
}

/// A live watcher (`codegraph_watch::ProjectWatcher` on inotify) sees
/// `src/sub`, which holds files alone, lose its search bit, and later get it
/// back. inotify reports a directory's mode change at the directory alone,
/// without an event for any file in it, so the watcher reconciles the whole
/// project: after each change the index equals a fresh `init` of the same
/// disk state, `c.ts` an error row while `src/sub` cannot be searched and an
/// indexed file again once it can.
#[cfg(target_os = "linux")]
#[test]
#[allow(clippy::field_reassign_with_default)] // WatchOptions has private test hooks.
fn a_watched_directory_whose_search_bit_goes_and_comes_back_converges_under_a_live_watcher() {
    use std::sync::{Arc, Mutex};

    use codegraph_watch::{ProjectWatcher, WatchOptions};

    const CASE: &str =
        "a_watched_directory_whose_search_bit_goes_and_comes_back_converges_under_a_live_watcher";
    const CANARY: &str = "canary.ts";
    if !modes_apply(CASE) {
        return;
    }
    let files = [("src/sub/c.ts", SUB_TS), ("src/uses.ts", USES_SUB)];
    let mut watch = Tree::new("watch", &files);
    watch.init();

    let synced = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let sink = Arc::clone(&synced);
    let mut options = WatchOptions::default();
    options.debounce = Duration::from_millis(200);
    // No periodic full reconcile: the case is the sync the events start.
    options.drift_sentinel = None;
    options.on_sync_complete = Some(Arc::new(move |outcome| {
        sink.lock()
            .expect("the completed syncs")
            .push(outcome.trigger_paths);
    }));
    let watcher = ProjectWatcher::start(&watch.root, options)
        .expect("start the watcher")
        .expect("watching is enabled for a temporary project");
    // The backend is reporting once a canary edit reaches a sync.
    let deadline = Instant::now() + REPORTED_WITHIN;
    let mut canary = String::new();
    for round in 1.. {
        canary = format!("export const canary = {round};\n");
        watch.write(CANARY, &canary, round);
        std::thread::sleep(Duration::from_millis(250));
        if synced
            .lock()
            .expect("the completed syncs")
            .iter()
            .flatten()
            .any(|path| path == CANARY)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "[{CASE}] the live watcher never reported the canary edit"
        );
    }
    // The watcher has run every sync the edits so far started once a second
    // passes without one and nothing is pending.
    let settle = |after: &str| {
        let deadline = Instant::now() + REPORTED_WITHIN;
        loop {
            synced.lock().expect("the completed syncs").clear();
            std::thread::sleep(Duration::from_secs(1));
            if synced.lock().expect("the completed syncs").is_empty()
                && watcher.pending_files().is_empty()
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "[{CASE}] the live watcher kept syncing after {after}"
            );
        }
    };
    settle("the canary edit");
    let fresh_files = [
        ("src/sub/c.ts", SUB_TS),
        ("src/uses.ts", USES_SUB),
        (CANARY, canary.as_str()),
    ];

    for (mode, step) in [(0o644, "loses its search bit"), (0o755, "gets it back")] {
        watch.chmod("src/sub", mode);
        let deadline = Instant::now() + REPORTED_WITHIN;
        while synced.lock().expect("the completed syncs").is_empty() {
            assert!(
                Instant::now() < deadline,
                "[{CASE}] no sync ran within {REPORTED_WITHIN:?} after src/sub {step}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        settle(&format!("src/sub {step}"));
        let mut fresh = Tree::new("fresh", &fresh_files);
        fresh.chmod("src/sub", mode);
        fresh.init();
        let case = format!("{CASE}: src/sub {step}");
        if mode == 0o644 {
            assert_rows(
                &case,
                &[&fresh, &watch],
                "src/sub/c.ts",
                &FileStamp::read_failed(DENIED),
            );
        } else {
            let row = watch.file_row("src/sub/c.ts");
            assert!(
                row.as_ref().is_some_and(|row| row.nodes > 0),
                "[{case}] the watch index holds src/sub/c.ts again: {row:?}"
            );
        }
        assert_converges(&case, &fresh, &[&watch]);
    }
    watcher.stop();
}
