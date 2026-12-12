//! A source file CodeGraph cannot read is reported and recorded, and the rest
//! of the project is indexed, as upstream does (#2928).
//!
//! A read that fails for a reason other than the file's absence (here the
//! file's mode denies it) leaves one error row: size -1, modification time 0
//! and an empty content hash, which no file on disk matches, the language its
//! path gives, the error `read failed: <kind>`, and no node. `init`, `index`
//! and `sync` exit 0 and end with one warning on standard error that counts
//! such files and names at most five of them, in path order, each escaped as
//! text output escapes a stored name. `status` stays current and lists no such
//! file as pending while it stays unreadable; once it is readable again, the
//! next sync indexes it. `status` counts such files, whatever their language,
//! apart from the files whose parse failed: `files --json` lists the row's
//! size and error, `status --json` counts them in `index.filesWithReadErrors`
//! and not in `index.filesWithParseErrors`, and the text report names up to
//! three, in path order and escaped, on a line of their own. When no source
//! file can be read, the summary of `init` and `index` says that no file could
//! be indexed, not that none was found.
//!
//! Every command runs with `CODEGRAPH_NO_DAEMON=1`, `CODEGRAPH_NO_WATCH=1`,
//! and its own home and MCP and HTTP registries. Root reads a file whatever
//! its mode, so run as root, each test says so and checks nothing.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use codegraph_core::IndexPaths;
use codegraph_watch::PendingSource;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

const OPEN_TS: &str = "export function opened(): number {\n  return 1;\n}\n";
const LOCKED_TS: &str = "export function locked(): number {\n  return 2;\n}\n";
/// [`LOCKED_TS`] rewritten, of another length.
const LOCKED_EDITED_TS: &str = "export function relocked(): number {\n  return 22;\n}\n";

/// A TypeScript file whose parse collapses to no symbols.
const BROKEN_TS: &str = "@@@ ### ((( === }}} <<<\n";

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
/// runs as root. Prints why a test checks nothing.
fn modes_apply(test: &str) -> bool {
    // SAFETY: `geteuid` takes nothing and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "[{test}] skipped: running as root, whom no file mode keeps out, so no file can be \
             made unreadable"
        );
        return false;
    }
    true
}

/// The warning `init`, `index` and `sync` end with when they could not read
/// the files named `escaped`, as text output writes their stored paths, in
/// path order: at most five named, then how many more.
fn unreadable_warning(escaped: &[&str]) -> String {
    let total = escaped.len();
    let mut named = escaped
        .iter()
        .take(5)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if total > 5 {
        write!(named, " (+{} more)", total - 5).expect("write to a String");
    }
    if total == 1 {
        format!("warning: 1 file could not be read, so its symbols are missing: {named}")
    } else {
        format!("warning: {total} files could not be read, so their symbols are missing: {named}")
    }
}

/// How many lines of `stderr` are exactly `line`.
fn lines_equal(stderr: &str, line: &str) -> usize {
    stderr
        .lines()
        .filter(|candidate| *candidate == line)
        .count()
}

/// The files `status` names on one of its warning lines, as text output
/// writes their stored paths, in path order: at most three, then how many
/// more.
fn status_sample(escaped: &[&str]) -> String {
    let mut named = escaped
        .iter()
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if escaped.len() > 3 {
        write!(named, " (+{} more)", escaped.len() - 3).expect("write to a String");
    }
    named
}

/// The line the text `status` gives the files named `escaped` that the index
/// could not read.
fn status_unreadable_line(escaped: &[&str]) -> String {
    let named = status_sample(escaped);
    match escaped.len() {
        1 => format!(
            "⚠ 1 file could not be read, so its symbols are missing: {named} — \
             `codegraph files --json` shows the errors"
        ),
        total => format!(
            "⚠ {total} files could not be read, so their symbols are missing: {named} — \
             `codegraph files --json` shows the errors"
        ),
    }
}

/// The line the text `status` gives one file whose parse failed, named
/// `escaped`.
fn status_parse_error_line(escaped: &str) -> String {
    format!(
        "⚠ 1 file could not be parsed, so its symbols are missing: {escaped} — \
         `codegraph files --json` shows the errors"
    )
}

/// The three counts of files missing their symbols under `status --json`'s
/// `index`.
fn missing_symbol_counts(status: &Value) -> Value {
    let index = &status["index"];
    json!({
        "filesNeedingReindex": index["filesNeedingReindex"],
        "filesWithParseErrors": index["filesWithParseErrors"],
        "filesWithReadErrors": index["filesWithReadErrors"],
    })
}

/// The entry of `path` in the output of `files --json`.
#[track_caller]
fn listed<'a>(files: &'a [Value], path: &str) -> &'a Value {
    files
        .iter()
        .find(|file| file["path"] == path)
        .unwrap_or_else(|| panic!("files --json lists no {path:?}: {files:#?}"))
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

/// What a finished command printed.
struct Printed {
    stdout: String,
    stderr: String,
}

/// A project in a new directory under the system temp dir, beside its own
/// home and registries. Every mode a test changes is put back, latest first,
/// before the directory is removed.
struct Project {
    scratch: PathBuf,
    root: PathBuf,
    modes: Vec<(PathBuf, u32)>,
}

impl Project {
    /// A project of `files`, each a project-relative path and its content,
    /// not indexed yet.
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let scratch = loop {
            let path = std::env::temp_dir().join(format!(
                "cg-unreadable-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path.canonicalize().expect("canonical scratch path"),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create {}: {error}", path.display()),
            }
        };
        let root = scratch.join("project");
        fs::create_dir_all(&root).expect("create the project");
        fs::create_dir(scratch.join("home")).expect("create the home directory");
        let project = Self {
            scratch,
            root,
            modes: Vec::new(),
        };
        for &(path, content) in files {
            project.write(path, content);
        }
        project
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn write(&self, relative: &str, content: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().expect("a project file has a directory"))
            .expect("create a project directory");
        fs::write(&path, content).unwrap_or_else(|error| panic!("write {relative}: {error}"));
    }

    /// Sets the permission bits of `relative`.
    fn chmod(&mut self, relative: &str, mode: u32) {
        let path = self.path(relative);
        let before = fs::symlink_metadata(&path)
            .unwrap_or_else(|error| panic!("stat {relative}: {error}"))
            .permissions()
            .mode()
            & 0o7777;
        self.modes.push((path.clone(), before));
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))
            .unwrap_or_else(|error| panic!("chmod {mode:o} {relative}: {error}"));
    }

    /// The file at `relative` must refuse this process a read: what the
    /// test's mode change is for.
    #[track_caller]
    fn assert_unreadable(&self, relative: &str) {
        match fs::File::open(self.path(relative)) {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
            other => panic!("{relative} must refuse a read once its mode changed: {other:?}"),
        }
    }

    /// The built binary with no inherited index directory, config or log
    /// filter; its own home and registries; no daemon and no watcher.
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
        command
            .env_remove("CODEGRAPH_DIR")
            .env_remove("APP_CONFIG")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("RUST_LOG")
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", self.scratch.join("home"))
            .env(
                "CODEGRAPH_MCP_REGISTRY_DIR",
                self.scratch.join("mcp-registry"),
            )
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.scratch.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1");
        command
    }

    /// Run `codegraph <args> <project>`; it must exit 0.
    #[track_caller]
    fn run(&self, args: &[&str]) -> Printed {
        let output = self
            .command()
            .args(args)
            .arg(&self.root)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("codegraph {args:?}: spawn: {error}"));
        let printed = Printed {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        assert!(
            output.status.success(),
            "codegraph {} <project>: {}\n--- stdout\n{}--- stderr\n{}",
            args.join(" "),
            output.status,
            printed.stdout,
            printed.stderr.escape_debug()
        );
        printed
    }

    /// `codegraph status --json`: the index must be current, with nothing
    /// pending.
    #[track_caller]
    fn assert_current_and_nothing_pending(&self, when: &str) {
        let printed = self.run(&["status", "--json"]);
        let status: Value = serde_json::from_str(&printed.stdout)
            .unwrap_or_else(|error| panic!("{when}: status --json is not JSON: {error}"));
        assert_eq!(
            status["extractionStatus"], "current",
            "{when}: status --json: {status:#}"
        );
        let nothing = json!({
            "added": 0,
            "modified": 0,
            "removed": 0,
            "addedPaths": [],
            "modifiedPaths": [],
            "removedPaths": [],
        });
        assert_eq!(
            status["pendingChanges"], nothing,
            "{when}: status --json lists pending changes"
        );
    }

    /// `codegraph status --json`.
    #[track_caller]
    fn status_json(&self, when: &str) -> Value {
        let printed = self.run(&["status", "--json"]);
        serde_json::from_str(&printed.stdout)
            .unwrap_or_else(|error| panic!("{when}: status --json is not JSON: {error}"))
    }

    /// `codegraph files --json -p <project>`: one entry per indexed file.
    #[track_caller]
    fn files_json(&self, when: &str) -> Vec<Value> {
        let printed = self.run(&["files", "--json", "-p"]);
        serde_json::from_str(&printed.stdout)
            .unwrap_or_else(|error| panic!("{when}: files --json is not a JSON array: {error}"))
    }

    /// The index read with `immutable=1`: no lock, and no `-wal` or `-shm`
    /// beside it, which the CLI would refuse.
    fn index(&self) -> Connection {
        let db = IndexPaths::resolve(&self.root, None)
            .expect("resolve the index paths")
            .current_db();
        let mut uri = String::from("file:");
        for byte in db.to_str().expect("the index path is UTF-8").bytes() {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
                uri.push(char::from(byte));
            } else {
                write!(uri, "%{byte:02X}").expect("write to a String");
            }
        }
        uri.push_str("?immutable=1");
        Connection::open_with_flags(
            &uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .expect("open the index")
    }

    /// The stored row of `path`, if any.
    fn row(&self, path: &str) -> Option<FileStamp> {
        let row = self.index().query_row(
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
            Err(error) => panic!("read the row of {path}: {error}"),
        }
    }

    /// How many function nodes are named `name`.
    fn functions_named(&self, name: &str) -> i64 {
        self.index()
            .query_row(
                "SELECT count(*) FROM nodes WHERE kind = 'function' AND name = ?1",
                [name],
                |row| row.get(0),
            )
            .expect("count the functions")
    }

    /// The row of `path` must be that of a readable file of `content`, whose
    /// one function is `function`.
    #[track_caller]
    fn assert_indexed(&self, when: &str, path: &str, content: &str, function: &str) {
        let row = self
            .row(path)
            .unwrap_or_else(|| panic!("{when}: no row of {path}"));
        assert!(
            row.size == content.len() as i64 && row.errors.is_none() && row.nodes > 0,
            "{when}: {path} is not indexed from its content: {row:?}"
        );
        assert_eq!(self.functions_named(function), 1, "{when}: {function}");
    }

    /// The row of each of `paths` must be the error row of a denied read.
    #[track_caller]
    fn assert_read_failed(&self, when: &str, paths: &[&str]) {
        for path in paths {
            assert_eq!(
                self.row(path),
                Some(FileStamp::read_failed(DENIED)),
                "{when}: the row of {path}"
            );
        }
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
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        for (path, mode) in self.modes.iter().rev() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(*mode));
        }
        let _ = fs::remove_dir_all(&self.scratch);
    }
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// `init` and `index --force` with one file the project's mode denies: both
/// exit 0, warn about it, index the other file, and leave the error row;
/// `status` is current with nothing pending.
#[test]
fn init_records_an_unreadable_file_and_indexes_the_rest() {
    const TEST: &str = "init_records_an_unreadable_file_and_indexes_the_rest";
    if !modes_apply(TEST) {
        return;
    }
    let mut project = Project::new(&[("src/open.ts", OPEN_TS), ("src/locked.ts", LOCKED_TS)]);
    project.chmod("src/locked.ts", 0o000);
    project.assert_unreadable("src/locked.ts");
    let warning = unreadable_warning(&["src/locked.ts"]);
    for args in [&["init"][..], &["index", "--force"][..]] {
        let when = args.join(" ");
        let printed = project.run(args);
        assert_eq!(
            lines_equal(&printed.stderr, &warning),
            1,
            "{when}: standard error must end with `{warning}`\n{}",
            printed.stderr.escape_debug()
        );
        project.assert_indexed(&when, "src/open.ts", OPEN_TS, "opened");
        project.assert_read_failed(&when, &["src/locked.ts"]);
        assert_eq!(project.functions_named("locked"), 0, "{when}");
        project.assert_current_and_nothing_pending(&when);
    }
}

/// `init` and `index --force` of a project none of whose source files can be
/// read: the summary on standard output says that no file could be indexed,
/// not that none was found, and then counts the skipped files, and the
/// warning names them. A file in a language CodeGraph does not index beside
/// them does not make it the summary of a project without a supported file.
#[test]
fn a_project_with_no_readable_source_file_says_none_could_be_indexed() {
    const TEST: &str = "a_project_with_no_readable_source_file_says_none_could_be_indexed";
    if !modes_apply(TEST) {
        return;
    }
    let locked = ["src/a.ts", "src/b.ts"];
    let warning = unreadable_warning(&locked);
    for (layout, beside) in [
        ("only unreadable source files", None),
        (
            "unreadable source files beside a file in a language CodeGraph does not index",
            Some(("notes.move", "module notes {}\n")),
        ),
    ] {
        let mut files = vec![("src/a.ts", LOCKED_TS), ("src/b.ts", LOCKED_EDITED_TS)];
        files.extend(beside);
        let mut project = Project::new(&files);
        for path in locked {
            project.chmod(path, 0o000);
            project.assert_unreadable(path);
        }
        let initialized = format!("Initialized in {}", project.root.display());
        for args in [&["init"][..], &["index", "--force"][..]] {
            let when = format!("{} of {layout}", args.join(" "));
            let printed = project.run(args);
            let mut expected = vec!["No files could be indexed", "Skipped 2 files"];
            if args == ["init"] {
                expected.insert(0, initialized.as_str());
            }
            assert_eq!(
                printed.stdout.lines().collect::<Vec<_>>(),
                expected,
                "{when}: standard output"
            );
            assert_eq!(
                lines_equal(&printed.stderr, &warning),
                1,
                "{when}: standard error must end with `{warning}`\n{}",
                printed.stderr.escape_debug()
            );
            project.assert_read_failed(&when, &locked);
        }
    }
}

/// A file indexed readable is rewritten and loses its read permission:
/// `sync` exits 0, warns about it, and replaces its nodes with the error
/// row, which `status` does not list as pending. Readable again, with its
/// stat unchanged, the next sync indexes its content.
#[test]
fn sync_records_a_file_that_becomes_unreadable_and_indexes_it_once_readable() {
    const TEST: &str = "sync_records_a_file_that_becomes_unreadable_and_indexes_it_once_readable";
    if !modes_apply(TEST) {
        return;
    }
    let mut project = Project::new(&[("src/open.ts", OPEN_TS), ("src/locked.ts", LOCKED_TS)]);
    project.run(&["init"]);
    project.assert_indexed("init", "src/locked.ts", LOCKED_TS, "locked");
    project.write("src/locked.ts", LOCKED_EDITED_TS);
    project.chmod("src/locked.ts", 0o000);
    project.assert_unreadable("src/locked.ts");

    let warning = unreadable_warning(&["src/locked.ts"]);
    let printed = project.run(&["sync"]);
    assert_eq!(
        lines_equal(&printed.stderr, &warning),
        1,
        "sync: standard error must end with `{warning}`\n{}",
        printed.stderr.escape_debug()
    );
    project.assert_read_failed("sync", &["src/locked.ts"]);
    assert_eq!(project.functions_named("locked"), 0, "sync");
    assert_eq!(project.functions_named("relocked"), 0, "sync");
    project.assert_indexed("sync", "src/open.ts", OPEN_TS, "opened");
    project.assert_current_and_nothing_pending("sync");

    project.chmod("src/locked.ts", 0o644);
    let printed = project.run(&["sync"]);
    assert_eq!(
        lines_equal(&printed.stderr, &warning),
        0,
        "the sync after the file became readable: {}",
        printed.stderr.escape_debug()
    );
    let when = "the sync after the file became readable";
    project.assert_indexed(when, "src/locked.ts", LOCKED_EDITED_TS, "relocked");
    project.assert_current_and_nothing_pending(when);
}

/// Seven files the project's mode denies, one named with an escape sequence:
/// the warning counts all seven and names the first five in path order, the
/// escape sequence escaped and never raw.
#[test]
fn the_warning_names_at_most_five_files_each_escaped() {
    const TEST: &str = "the_warning_names_at_most_five_files_each_escaped";
    if !modes_apply(TEST) {
        return;
    }
    // Stored path, and as text output writes it; in path order (ESC sorts
    // before the digits).
    let locked = [
        ("src/locked-\u{1b}[2J.ts", "src/locked-\\u{001B}[2J.ts"),
        ("src/locked-0.ts", "src/locked-0.ts"),
        ("src/locked-1.ts", "src/locked-1.ts"),
        ("src/locked-2.ts", "src/locked-2.ts"),
        ("src/locked-3.ts", "src/locked-3.ts"),
        ("src/locked-4.ts", "src/locked-4.ts"),
        ("src/locked-5.ts", "src/locked-5.ts"),
    ];
    let mut files = vec![("src/open.ts", OPEN_TS)];
    files.extend(locked.iter().map(|&(stored, _)| (stored, LOCKED_TS)));
    let mut project = Project::new(&files);
    for (stored, _) in locked {
        project.chmod(stored, 0o000);
    }
    let printed = project.run(&["init"]);
    let escaped = locked.map(|(_, escaped)| escaped);
    let warning = unreadable_warning(&escaped);
    assert!(
        warning.ends_with(", src/locked-3.ts (+2 more)"),
        "{warning}"
    );
    assert_eq!(
        lines_equal(&printed.stderr, &warning),
        1,
        "init: standard error must end with `{warning}`\n{}",
        printed.stderr.escape_debug()
    );
    assert!(
        !printed.stderr.contains(locked[0].0),
        "init writes a stored name raw: {}",
        printed.stderr.escape_debug()
    );
    let stored = locked.map(|(stored, _)| stored);
    project.assert_read_failed("init", &stored);
    project.assert_indexed("init", "src/open.ts", OPEN_TS, "opened");
}

/// In a git repository whose commit holds a file the project's mode now
/// denies (git lists it modified, unable to read it), `init` records the
/// error row, and the git fast path, like the full inventory, lists nothing
/// pending while the file stays unreadable; a sync keeps the row.
#[test]
fn a_git_project_lists_no_unreadable_file_as_pending() {
    const TEST: &str = "a_git_project_lists_no_unreadable_file_as_pending";
    if !modes_apply(TEST) {
        return;
    }
    if !git_available() {
        eprintln!("[{TEST}] skipped: no git");
        return;
    }
    let mut project = Project::new(&[("src/open.ts", OPEN_TS), ("src/locked.ts", LOCKED_TS)]);
    project.git(&["init", "-q", "."]);
    fs::create_dir_all(project.path(".git/info")).expect("create .git/info");
    fs::write(project.path(".git/info/exclude"), ".codegraph/\n").expect("write the exclude");
    for (key, value) in [
        ("core.autocrlf", "false"),
        ("core.ignorecase", "false"),
        ("core.precomposeunicode", "false"),
    ] {
        project.git(&["config", key, value]);
    }
    project.git(&["add", "-A"]);
    project.git(&["commit", "-q", "-m", "init"]);
    project.chmod("src/locked.ts", 0o000);
    project.assert_unreadable("src/locked.ts");

    project.run(&["init"]);
    project.assert_read_failed("init", &["src/locked.ts"]);
    project.assert_current_and_nothing_pending("init");
    let paths = IndexPaths::resolve(&project.root, None).expect("resolve the index paths");
    let store = codegraph_store::Store::open_for_read(
        &paths,
        Instant::now() + Duration::from_secs(30),
        || false,
    )
    .expect("open the index for reading");
    let (pending, source) =
        codegraph_watch::pending_project_changes_detailed(&project.root, &store)
            .expect("the pending changes");
    let full =
        codegraph_watch::pending_full_inventory(&project.root, &store).expect("the full inventory");
    drop(store);
    assert_eq!(
        source,
        PendingSource::GitFastPath,
        "which computation answered (a system or global git attributes file keeps the git \
         fast path off)"
    );
    assert!(
        pending.is_empty() && full.is_empty(),
        "fast path {pending:?}, full inventory {full:?}"
    );
    project.run(&["sync"]);
    project.assert_read_failed("sync", &["src/locked.ts"]);
    project.assert_current_and_nothing_pending("sync");
}

/// `status` counts a file the index could not read apart from the files
/// whose parse failed. `files --json` lists the row's size -1 and its one
/// error; `status --json` counts the file in `index.filesWithReadErrors` and
/// not in `index.filesWithParseErrors`; the text report names it on a line of
/// its own and does not call the index up to date. Once a sync reads the
/// file, the count is 0, the line is gone, and the index is up to date.
#[test]
fn status_counts_an_unreadable_file_apart_from_parse_errors() {
    const TEST: &str = "status_counts_an_unreadable_file_apart_from_parse_errors";
    if !modes_apply(TEST) {
        return;
    }
    let mut project = Project::new(&[("src/open.ts", OPEN_TS), ("src/locked.ts", LOCKED_TS)]);
    project.chmod("src/locked.ts", 0o000);
    project.assert_unreadable("src/locked.ts");
    project.run(&["init"]);

    let files = project.files_json("init");
    assert_eq!(
        listed(&files, "src/locked.ts"),
        &json!({
            "path": "src/locked.ts",
            "isTest": false,
            "language": "typescript",
            "nodeCount": 0,
            "size": -1,
            "errors": [DENIED],
        }),
        "init: files --json"
    );
    let status = project.status_json("init");
    assert_eq!(
        missing_symbol_counts(&status),
        json!({
            "filesNeedingReindex": 0,
            "filesWithParseErrors": 0,
            "filesWithReadErrors": 1,
        }),
        "init: status --json: {status:#}"
    );
    let text = project.run(&["status"]).stdout;
    let line = status_unreadable_line(&["src/locked.ts"]);
    assert_eq!(
        lines_equal(&text, &line),
        1,
        "init: status must name the file on `{line}`:\n{text}"
    );
    assert!(
        !text.contains("could not be parsed") && !text.contains("Index is up to date"),
        "init: status calls the unreadable file a parse failure or the index up to date:\n{text}"
    );

    project.chmod("src/locked.ts", 0o644);
    project.run(&["sync"]);
    let when = "the sync after the file became readable";
    let status = project.status_json(when);
    assert_eq!(
        missing_symbol_counts(&status),
        json!({
            "filesNeedingReindex": 0,
            "filesWithParseErrors": 0,
            "filesWithReadErrors": 0,
        }),
        "{when}: status --json: {status:#}"
    );
    let text = project.run(&["status"]).stdout;
    assert!(
        !text.contains("could not be read") && text.contains("Index is up to date"),
        "{when}: status:\n{text}"
    );
}

/// Files the index could not read, of any language, a YAML file among them,
/// beside a file whose parse failed: `files --json` lists the YAML file's row
/// as it lists a TypeScript one's, `status --json` counts each group apart,
/// and the text report names up to three of the unreadable files in path
/// order, escaped and never raw, on their own line, and the file that did not
/// parse on the line it has always had.
#[test]
fn status_names_unreadable_files_of_any_language_apart_from_a_parse_error() {
    const TEST: &str = "status_names_unreadable_files_of_any_language_apart_from_a_parse_error";
    if !modes_apply(TEST) {
        return;
    }
    // Stored path, and as text output writes it; in path order (ESC sorts
    // before the digits, and `-` before `.`).
    let locked = [
        ("config.yaml", "config.yaml"),
        ("src/locked-\u{1b}[2J.ts", "src/locked-\\u{001B}[2J.ts"),
        ("src/locked-0.ts", "src/locked-0.ts"),
        ("src/locked.ts", "src/locked.ts"),
    ];
    let mut files = vec![
        ("src/open.ts", OPEN_TS),
        ("src/broken.ts", BROKEN_TS),
        ("config.yaml", "name: locked\n"),
    ];
    files.extend(locked[1..].iter().map(|&(stored, _)| (stored, LOCKED_TS)));
    let mut project = Project::new(&files);
    for (stored, _) in locked {
        project.chmod(stored, 0o000);
        project.assert_unreadable(stored);
    }
    project.run(&["init"]);

    let files = project.files_json("init");
    assert_eq!(
        listed(&files, "config.yaml"),
        &json!({
            "path": "config.yaml",
            "isTest": false,
            "language": "yaml",
            "nodeCount": 0,
            "size": -1,
            "errors": [DENIED],
        }),
        "init: files --json"
    );
    let status = project.status_json("init");
    assert_eq!(
        missing_symbol_counts(&status),
        json!({
            "filesNeedingReindex": 0,
            "filesWithParseErrors": 1,
            "filesWithReadErrors": 4,
        }),
        "init: status --json: {status:#}"
    );
    let text = project.run(&["status"]).stdout;
    let escaped = locked.map(|(_, escaped)| escaped);
    let unreadable = status_unreadable_line(&escaped);
    assert!(
        unreadable
            .contains(": config.yaml, src/locked-\\u{001B}[2J.ts, src/locked-0.ts (+1 more) — "),
        "{unreadable}"
    );
    let unparsed = status_parse_error_line("src/broken.ts");
    for line in [&unreadable, &unparsed] {
        assert_eq!(
            lines_equal(&text, line),
            1,
            "init: status must print `{line}`:\n{text}"
        );
    }
    assert!(
        !text.contains('\u{1b}'),
        "init: status writes a stored name raw:\n{}",
        text.escape_debug()
    );
}

/// A file whose name starts the way the error of a failed read does, and
/// whose parse failed, is a file that did not parse: `init` does not count it
/// among the files it could not read, and `status` counts and names it among
/// the parse failures, apart from the file the index could not read.
#[test]
fn a_parse_error_of_a_file_named_like_a_read_failure_stays_a_parse_error() {
    const TEST: &str = "a_parse_error_of_a_file_named_like_a_read_failure_stays_a_parse_error";
    if !modes_apply(TEST) {
        return;
    }
    let named_like_one = "read failed: broken.ts";
    let mut project = Project::new(&[
        ("src/open.ts", OPEN_TS),
        ("src/locked.ts", LOCKED_TS),
        (named_like_one, BROKEN_TS),
    ]);
    project.chmod("src/locked.ts", 0o000);
    project.assert_unreadable("src/locked.ts");
    let printed = project.run(&["init"]);
    let warning = unreadable_warning(&["src/locked.ts"]);
    let read_warnings = printed
        .stderr
        .lines()
        .filter(|line| line.contains("could not be read"))
        .collect::<Vec<_>>();
    assert_eq!(
        read_warnings,
        [warning.as_str()],
        "init: standard error\n{}",
        printed.stderr.escape_debug()
    );

    let status = project.status_json("init");
    assert_eq!(
        missing_symbol_counts(&status),
        json!({
            "filesNeedingReindex": 0,
            "filesWithParseErrors": 1,
            "filesWithReadErrors": 1,
        }),
        "init: status --json: {status:#}"
    );
    let text = project.run(&["status"]).stdout;
    for line in [
        status_unreadable_line(&["src/locked.ts"]),
        status_parse_error_line(named_like_one),
    ] {
        assert_eq!(
            lines_equal(&text, &line),
            1,
            "init: status must print `{line}`:\n{text}"
        );
    }
}
