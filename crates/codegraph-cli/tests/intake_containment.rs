//! Project intake keeps only the names the index can store exactly as named.
//!
//! On Linux and macOS a backslash is an ordinary byte of a file name, and on
//! Linux a name need not be UTF-8. With the backslash taken for a separator, a
//! name can lead outside the project root, name an absolute path, or alias
//! another file of the project; decoded lossily, a name that is not UTF-8
//! names no file at all. `init` skips every such name, reads nothing through
//! it, and succeeds; `status` and `sync` agree with a fresh `init`; and stdout
//! and `--json` output are those of the same tree without such names.
//!
//! Each tree lives in `<tmp>/cg-intake-<pid>-<nanos>-<seq>/`: the project root
//! is `repo/`, and `outside/` and `outdir/` beside it hold the files such a
//! name could reach. The names are created at run time; the repository commits
//! none, as a Windows checkout could not hold them.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_bench::oracle::{canonicalize_db, diff_canonical};
use codegraph_core::IndexPaths;
use codegraph_store::Store;
use serde_json::{Value, json};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// The files every tree holds under names the index can store, by path.
const REAL: [(&str, &str); 5] = [
    ("a/b.cs", "public class RealAB {}\n"),
    ("a/ina.cs", "public class RealAIna {}\n"),
    ("d/y.cs", "public class RealDY {}\n"),
    ("inside.cs", "public class RealInside {}\n"),
    ("x.cs", "public class RealX {}\n"),
];

/// The classes and methods of the files only such a name reaches start with
/// one of these: the files outside the root, and the named files themselves.
const UNREAD: [&str; 3] = ["Decoy", "Outdir", "Outside"];

/// A sandbox holding the project root `repo/` and, beside it, `outside/` and
/// `outdir/`; removed on drop.
struct Tree {
    base: PathBuf,
    repo: PathBuf,
    project: String,
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl Tree {
    /// A project root holding nothing yet.
    fn empty() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let base =
            std::env::temp_dir().join(format!("cg-intake-{}-{nanos}-{seq}", std::process::id()));
        fs::create_dir_all(base.join("repo")).unwrap();
        // The CLI prints the project path as given: a canonical one keeps the
        // comparisons independent of a linked temp directory (macOS).
        let base = fs::canonicalize(&base).unwrap();
        let repo = base.join("repo");
        let project = repo.to_str().expect("a UTF-8 temp directory").to_string();
        Self {
            base,
            repo,
            project,
        }
    }

    /// A project root holding the [`REAL`] files.
    fn real() -> Self {
        let tree = Self::empty();
        for (path, contents) in REAL {
            touch(&tree.repo, path, contents);
        }
        tree
    }

    /// [`Tree::real`] plus the names of [`Tree::add_decoys`].
    fn decoyed() -> Self {
        let tree = Self::real();
        tree.add_decoys();
        tree
    }

    fn project(&self) -> &str {
        &self.project
    }

    fn db(&self) -> PathBuf {
        IndexPaths::resolve(&self.repo, None)
            .expect("resolve the index paths")
            .current_db()
    }

    /// Adds names that read as another path once a backslash is taken for a
    /// separator, each file declaring its own class, and the files outside the
    /// root they would then reach.
    fn add_decoys(&self) {
        touch(
            &self.base,
            "outside/secret.cs",
            "public class OutsideSecret { public void OutsideToken() {} }\n",
        );
        touch(&self.base, "outdir/z.cs", "public class OutdirZ {}\n");
        let outside = self.base.join("outside");
        let rooted = format!(
            "{}\\secret.cs",
            outside.to_str().unwrap().replace('/', "\\")
        );
        for (name, contents) in [
            // ../outside/secret.cs
            ("..\\outside\\secret.cs", "public class DecoyParent {}\n"),
            // the same file by its absolute path
            (rooted.as_str(), "public class DecoyRooted {}\n"),
            // a/../../outside/secret.cs
            (
                "a\\..\\..\\outside\\secret.cs",
                "public class DecoyClimb {}\n",
            ),
            // ./x.cs, another name for x.cs
            (".\\x.cs", "public class DecoyDot {}\n"),
            // a//b.cs, another name for a/b.cs
            ("a\\\\b.cs", "public class DecoyDouble {}\n"),
            // y.cs in the directory `d\`: d//y.cs, another name for d/y.cs
            ("d\\/y.cs", "public class DecoyDirectory {}\n"),
            // z.cs in the directory `..\outdir`: ../outdir/z.cs
            ("..\\outdir/z.cs", "public class DecoyOutdir {}\n"),
        ] {
            touch(&self.repo, name, contents);
        }
    }

    /// Edits a file outside the root that one of the names reaches, removes
    /// one name, and adds another that reaches a new file outside the root.
    fn change_decoys(&self) {
        touch(
            &self.base,
            "outside/secret.cs",
            "public class OutsideSecret {}\npublic class OutsideEdited {}\n",
        );
        fs::remove_file(self.repo.join(".\\x.cs")).unwrap();
        touch(
            &self.base,
            "outside/later.cs",
            "public class OutsideLater {}\n",
        );
        touch(
            &self.repo,
            "..\\outside\\later.cs",
            "public class DecoyLater {}\n",
        );
    }
}

fn touch(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// Runs the CLI with no daemon and no watcher, requires it to succeed, and
/// returns its stdout.
fn codegraph(args: &[&str]) -> String {
    run(args).0
}

/// [`codegraph`], returning stdout and stderr.
fn run(args: &[&str]) -> (String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .args(args)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1")
        // The log level stays the default, so a debug line never reaches stderr.
        .env_remove("RUST_LOG")
        .env_remove("CODEGRAPH_DEBUG")
        .output()
        .expect("run the codegraph binary");
    assert!(
        output.status.success(),
        "codegraph {args:?} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The start of the one line `init`, `index` and `sync` print on stderr for
/// the names they skipped.
const SKIPPED: &str = "warning: skipped ";

/// The lines of `stderr` that report skipped names.
fn skipped_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.contains("cannot store exactly"))
        .collect()
}

/// The indexed file paths and the names of the indexed nodes, sorted.
fn indexed(tree: &Tree) -> (Vec<String>, Vec<String>) {
    let paths = IndexPaths::resolve(&tree.repo, None).expect("resolve the index paths");
    let store = Store::open_for_read(&paths, Instant::now() + Duration::from_secs(30), || false)
        .expect("open the index for reading");
    let mut files: Vec<String> = store
        .all_files()
        .unwrap()
        .into_iter()
        .map(|file| file.path)
        .collect();
    files.sort();
    let mut names: Vec<String> = store
        .all_nodes()
        .unwrap()
        .into_iter()
        .map(|node| node.name)
        .collect();
    names.sort();
    (files, names)
}

fn real_paths() -> Vec<&'static str> {
    REAL.iter().map(|(path, _)| *path).collect()
}

/// `status --json` finds the index current with nothing pending.
fn assert_nothing_pending(tree: &Tree, when: &str) {
    let status: Value = serde_json::from_str(&codegraph(&["status", tree.project(), "--json"]))
        .expect("status --json prints JSON");
    assert_eq!(status["extractionStatus"], "current", "{when}: {status}");
    assert_eq!(
        status["pendingChanges"],
        json!({
            "added": 0, "addedPaths": [],
            "modified": 0, "modifiedPaths": [],
            "removed": 0, "removedPaths": [],
        }),
        "{when}: status reports changes a fresh init of the tree would not make"
    );
}

/// The index of `synced` equals that of `fresh`, an `init` of the same files.
fn assert_equals_fresh_init(synced: &Tree, fresh: &Tree) {
    assert_eq!(
        indexed(synced).0,
        indexed(fresh).0,
        "the synced index holds other files than a fresh init"
    );
    let expected = canonicalize_db(&fresh.db()).expect("canonicalize the fresh index");
    let actual = canonicalize_db(&synced.db()).expect("canonicalize the synced index");
    diff_canonical(&expected, &actual, None).expect("the synced index equals a fresh init");
}

/// `init` stores none of the names and reads nothing through them: neither
/// the files outside the root nor the named files themselves.
#[test]
fn init_neither_indexes_nor_reads_names_it_cannot_store() {
    let tree = Tree::decoyed();
    codegraph(&["init", tree.project()]);
    let (files, names) = indexed(&tree);
    assert_eq!(
        files,
        real_paths(),
        "only the names the index can store are indexed"
    );
    let unread: Vec<&String> = names
        .iter()
        .filter(|name| UNREAD.iter().any(|prefix| name.starts_with(prefix)))
        .collect();
    assert!(
        unread.is_empty(),
        "init read files through names it cannot store: {unread:?}"
    );
}

/// `a\b.cs` with no `a/b.cs` for it to alias: `init` skips the name and
/// succeeds instead of failing to read `a/b.cs`.
#[test]
fn init_succeeds_beside_a_backslash_name_that_aliases_no_file() {
    let tree = Tree::empty();
    touch(&tree.repo, "inside.cs", "public class RealInside {}\n");
    touch(&tree.repo, "a\\b.cs", "public class DecoyLone {}\n");
    codegraph(&["init", tree.project()]);
    assert_eq!(indexed(&tree).0, ["inside.cs"]);
    assert_nothing_pending(&tree, "after init");
}

/// A file and a directory whose names are not UTF-8: `init` skips both and
/// succeeds instead of failing to read them under a lossy name (Linux; macOS
/// refuses to create such a name).
#[cfg(target_os = "linux")]
#[test]
fn init_succeeds_beside_names_that_are_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tree = Tree::empty();
    touch(&tree.repo, "inside.cs", "public class RealInside {}\n");
    fs::write(
        tree.repo.join(OsStr::from_bytes(b"b\xff.cs")),
        "public class DecoyFile {}\n",
    )
    .unwrap();
    let directory = tree.repo.join(OsStr::from_bytes(b"d\xfe"));
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("z.cs"), "public class DecoyBelow {}\n").unwrap();
    let (_, stderr) = run(&["init", tree.project()]);
    assert_eq!(
        skipped_lines(&stderr),
        [concat!(
            "warning: skipped 2 path(s) whose names CodeGraph cannot store exactly ",
            r#"(a backslash, or not valid UTF-8): "b\xFF.cs", "d\xFE""#
        )],
        "init names the skipped paths, escaped, on stderr:\n{stderr}"
    );
    assert_eq!(indexed(&tree).0, ["inside.cs"]);
    assert_nothing_pending(&tree, "after init");
}

/// Such names arriving after `init`, as a pull would bring them, are pending
/// nowhere: `status` reports no change before or after `sync`, and the synced
/// index equals a fresh `init` of the same tree.
#[test]
fn status_and_sync_agree_with_a_fresh_init_when_such_names_arrive() {
    let tree = Tree::real();
    codegraph(&["init", tree.project()]);
    tree.add_decoys();
    assert_nothing_pending(&tree, "after the names arrive");
    codegraph(&["sync", tree.project()]);
    assert_nothing_pending(&tree, "after sync");
    let fresh = Tree::decoyed();
    codegraph(&["init", fresh.project()]);
    assert_equals_fresh_init(&tree, &fresh);
}

/// Editing a file such a name reaches, removing one name and adding another
/// leave nothing pending either, and `sync` still equals a fresh `init`.
#[test]
fn status_and_sync_agree_with_a_fresh_init_when_such_names_change() {
    let tree = Tree::decoyed();
    codegraph(&["init", tree.project()]);
    tree.change_decoys();
    assert_nothing_pending(&tree, "after the names change");
    codegraph(&["sync", tree.project()]);
    assert_nothing_pending(&tree, "after sync");
    let fresh = Tree::decoyed();
    fresh.change_decoys();
    codegraph(&["init", fresh.project()]);
    assert_equals_fresh_init(&tree, &fresh);
}

/// What `init`, `status`, `files`, `sync` and `index` print on stdout, and
/// their `--json` output, are those of the same tree without such names:
/// anything CodeGraph says about the names goes to stderr.
#[test]
fn stdout_and_json_are_those_of_the_tree_without_such_names() {
    let plain = Tree::real();
    let decoyed = Tree::decoyed();
    let expected = printed(&plain);
    let actual = printed(&decoyed);
    for ((command, want), (_, got)) in expected.iter().zip(&actual) {
        assert_eq!(
            got, want,
            "`codegraph {command}` prints otherwise beside such names"
        );
    }
}

/// Each command and what it prints on stdout, in order, with the project path,
/// the elapsed times, the index timestamp and the database size erased.
fn printed(tree: &Tree) -> Vec<(String, String)> {
    let project = tree.project();
    [
        vec!["init", project],
        vec!["status", project],
        vec!["status", project, "--json"],
        vec!["files", "-p", project, "--json"],
        vec!["sync", project],
        vec!["index", "--force", project],
    ]
    .into_iter()
    .map(|args| {
        let stdout = codegraph(&args).replace(project, "<project>");
        let shown = if args[0] == "status" && args.contains(&"--json") {
            let mut status: Value =
                serde_json::from_str(&stdout).expect("status --json prints JSON");
            for key in ["lastIndexed", "dbSizeBytes"] {
                if let Some(value) = status.get_mut(key) {
                    *value = json!("<erased>");
                }
            }
            status.to_string()
        } else {
            erase_volatile(&stdout)
        };
        (args.join(" ").replace(project, "<project>"), shown)
    })
    .collect()
}

/// Erases the elapsed time that ends a summary line (`… edges in 12ms`,
/// `Synced: … removed in 1.2s`), and the database size `status` shows.
fn erase_volatile(stdout: &str) -> String {
    stdout
        .lines()
        .map(|line| {
            let summary = line.contains(" edges in ") || line.starts_with("Synced: ");
            match line.rfind(" in ") {
                Some(at) if summary => &line[..at],
                _ if line.trim_start().starts_with("DB Size:") => "DB Size: <erased>",
                _ => line,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `init`, `index` and `sync` name the skipped paths in one line on stderr,
/// each escaped, so a newline or an escape sequence in a name never reaches
/// the terminal raw; `status` reads the same tree without a word about them.
#[test]
fn init_index_and_sync_name_the_skipped_paths_on_stderr() {
    let tree = Tree::empty();
    touch(&tree.repo, "inside.cs", "public class RealInside {}\n");
    touch(&tree.repo, "a\\b.cs", "public class DecoyLone {}\n");
    touch(&tree.repo, "d\\/y.cs", "public class DecoyDirectory {}\n");
    touch(
        &tree.repo,
        "e\\\n\u{1b}[31m.cs",
        "public class DecoyControl {}\n",
    );
    let expected = concat!(
        "warning: skipped 3 path(s) whose names CodeGraph cannot store exactly ",
        r#"(a backslash, or not valid UTF-8): "a\\b.cs", "d\\", "e\\\n\u{1b}[31m.cs""#
    );
    let project = tree.project();
    for args in [
        vec!["init", project],
        vec!["sync", project],
        vec!["index", "--force", project],
    ] {
        let (stdout, stderr) = run(&args);
        assert_eq!(
            skipped_lines(&stderr),
            [expected],
            "`codegraph {args:?}` names the skipped paths once on stderr:\n{stderr}"
        );
        assert!(
            !stderr.contains('\u{1b}') && !stdout.contains('\u{1b}'),
            "`codegraph {args:?}` printed a raw escape sequence"
        );
        assert!(
            !stdout.contains(SKIPPED),
            "`codegraph {args:?}` reported the skipped paths on stdout"
        );
    }
    for args in [vec!["status", project], vec!["status", project, "--json"]] {
        let (stdout, stderr) = run(&args);
        assert!(
            skipped_lines(&stderr).is_empty() && skipped_lines(&stdout).is_empty(),
            "`codegraph {args:?}` reports the skipped paths only at debug level:\n{stderr}"
        );
    }
    assert_eq!(indexed(&tree).0, ["inside.cs"]);
}
