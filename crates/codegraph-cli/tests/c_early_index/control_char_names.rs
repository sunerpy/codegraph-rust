//! Text output escapes the control characters a stored file name can hold.
//!
//! On Linux and macOS a file name can hold a line feed, an escape sequence, a
//! DEL or a bidirectional override, and the index stores the name exactly.
//! Written raw, such a name forges lines and Markdown structure in an agent's
//! context, runs escape sequences in a terminal, or reorders the text a reader
//! sees. Text output therefore writes the C0 controls, DEL, the C1 controls
//! and the bidirectional controls U+061C, U+200E, U+200F, U+2028, U+2029,
//! U+202A-U+202E and U+2066-U+2069 as `\u{XXXX}`, four upper-case hex digits.
//! JSON output carries the stored name, which a reader parses back.
//!
//! The project holds `src/a<LF>b.ts`, `src/c<ESC>[2Jd.ts`, `src/e<DEL>f.ts`
//! and `src/g<U+202E>h.ts`, created when the test runs. Each defines one
//! function, and the four call each other in a ring, so every answer names
//! files. Every command and session runs with `CODEGRAPH_NO_DAEMON=1`,
//! `CODEGRAPH_NO_WATCH=1`, and its own home and MCP and HTTP registries.
//!
//! - Every MCP tool, through a stdio session; once the files change on disk,
//!   the pending-sync list of `codegraph_status` and the stale-file notes too.
//! - Every CLI text command with its standard error, and the `output` field of
//!   `node --json` and `explore --json`, which is the MCP tool's Markdown.
//! - The text `prompt-hook` prints for an agent: an exploration, and a
//!   symbol-pointer hint.
//! - JSON output (`--json`, `context --format json`, `affected`, `export` and
//!   `codegraph_export`): each name parses back to the stored name, and no
//!   escaped form appears outside a Markdown field. `node --json` and
//!   `explore --json` print an envelope instead, `{command, query, output,
//!   isError}`: its `output` is the MCP tool's Markdown, which names each file
//!   escaped, and its `query` echoes the argument, so no field of it holds a
//!   name the index stores.
//! - `audit` on a Godot project whose resources and scenes carry such names
//!   ([`GODOT`]): orphans, dangling references, the sites that reference a
//!   path, the verify plan, and the same in `--json`.
//! - What `init`, `index`, `sync` and `status` print about files
//!   ([`COLLAPSED`], [`UNSUPPORTED`]): the warning for a file that parses to
//!   nothing, the files missing their symbols, and the extensions skipped in a
//!   project with no supported file.
//! - A path argument given the escaped form a text answer printed: it names
//!   the file it was printed for, as the stored name does. Read with its `\`
//!   as a separator, `src/a\u{000A}b.ts` is `src/a/u{000A}b.ts`; where that
//!   file exists too ([`DECOY`]), an answer names the file the path was
//!   printed for or lists both, and never the other file alone.
//! - The heading `callers`, `callees` and `impact` print for a definition, in
//!   the CLI and in MCP: a Vue component's qualified name starts with its
//!   stored path ([`COMPONENT`]), so it is escaped there as the path is.
//! - What `init`, `status`, `sync` and an index upgrade print about a file
//!   they cannot read, stat or list ([`LOCKED_DIRECTORY`]): a `chmod 000`
//!   file, a link to a `chmod 000` file outside the project, and a directory
//!   that cannot be listed or searched; and what an MCP session answers and
//!   logs about such a file or directory. The warning that names a file the
//!   index could not read, the pending list and the files tree that hold
//!   it, and the error about a directory that cannot be listed name the path
//!   escaped. Root is not stopped by `chmod 000`, so these checks are
//!   skipped for root.
//!
//! A text answer must hold no code point of the escaped set other than the
//! line feeds and tabs of its own layout, and no raw name; it must show the
//! escaped form of each name it is expected to name. Standard error may carry
//! colored log lines, so there only raw names count.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use codegraph_core::IndexPaths;
use codegraph_store::{CURRENT_EXTRACTION_VERSION, CURRENT_STORAGE_PROTOCOL, checksum_hex};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

/// Upper bound for a command to finish, and for a session to answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(30);
/// Upper bound for a session to report the edited files as pending.
const PENDING_WITHIN: Duration = Duration::from_secs(20);
/// Characters of an answer quoted in a failure.
const EXCERPT_CHARS: usize = 160;
/// A query that names the four functions.
const EXPLORE_QUERY: &str = "alphaLineFeed charlieEscape echoDelete golfOverride";
/// A task whose answer starts at two functions and reaches the other two.
const CONTEXT_TASK: &str = "how does alphaLineFeed reach golfOverride";
/// A prompt the hook answers with an exploration: it holds a call form.
const HOOK_CALL_PROMPT: &str = "what calls golfOverride()";
/// A prompt the hook answers with a symbol-pointer hint: prose words only.
const HOOK_PROSE_PROMPT: &str =
    "the alpha line feed, charlie escape, echo delete and golf override";

/// One file of a project.
struct Name {
    /// The project-relative path the index stores.
    stored: &'static str,
    /// The file name, the last segment of `stored`, as text output writes it.
    escaped: &'static str,
    /// A search query that finds the file's node and holds no control
    /// character; empty outside [`NAMES`].
    file_query: &'static str,
    /// The function the file defines; empty outside [`NAMES`].
    function: &'static str,
    /// The function it calls: the next file's; empty outside [`NAMES`].
    calls: &'static str,
}

/// A file of the audit or index-message projects, which define no function.
const fn other(stored: &'static str, escaped: &'static str) -> Name {
    Name {
        stored,
        escaped,
        file_query: "",
        function: "",
        calls: "",
    }
}

/// The Godot project's resources and scenes. The first names
/// `res/referenced.tres` and the missing `res://missing/ghost.tres`, the two
/// scenes attach `player.gd`, and nothing names any of the four.
static GODOT: [Name; 4] = [
    other("res/d\ne.tres", "d\\u{000A}e.tres"),
    other("res/o\u{1b}[2Jp.tres", "o\\u{001B}[2Jp.tres"),
    other("res/s\u{7f}t.tscn", "s\\u{007F}t.tscn"),
    other("res/u\u{202e}v.tscn", "u\\u{202E}v.tscn"),
];

/// TypeScript files that parse to nothing, beside a `src/ok.ts` that parses.
static COLLAPSED: [Name; 2] = [
    other("src/w\u{1b}[2Jx.ts", "w\\u{001B}[2Jx.ts"),
    other("src/y\nz.ts", "y\\u{000A}z.ts"),
];

/// The one file of a project with no supported file, and the entry `init`
/// lists for its extension, escaped: an extension is shown lower-cased.
const UNSUPPORTED: (&str, &str) = ("notes.a\u{1b}[2J", ".a\\u{001B}[2j (1)");

static NAMES: [Name; 4] = [
    Name {
        stored: "src/a\nb.ts",
        escaped: "a\\u{000A}b.ts",
        file_query: "b.ts",
        function: "alphaLineFeed",
        calls: "charlieEscape",
    },
    Name {
        stored: "src/c\u{1b}[2Jd.ts",
        escaped: "c\\u{001B}[2Jd.ts",
        file_query: "2Jd.ts",
        function: "charlieEscape",
        calls: "echoDelete",
    },
    Name {
        stored: "src/e\u{7f}f.ts",
        escaped: "e\\u{007F}f.ts",
        file_query: "f.ts",
        function: "echoDelete",
        calls: "golfOverride",
    },
    Name {
        stored: "src/g\u{202e}h.ts",
        escaped: "g\\u{202E}h.ts",
        file_query: "h.ts",
        function: "golfOverride",
        calls: "alphaLineFeed",
    },
];

/// A file at the project root whose name starts with a line feed, so its
/// stored path does too. [`cli_path_arguments_read_printed_paths_back`]
/// indexes it beside [`NAMES`]; its function calls the first one's.
static ROOT_LINE_FEED: Name = Name {
    stored: "\nhotel.ts",
    escaped: "\\u{000A}hotel.ts",
    file_query: "hotel.ts",
    function: "hotelLineFeed",
    calls: "alphaLineFeed",
};

/// The decoy project's file a printed path is taken for.
const DECOY_REAL: &str = "src/a\nb.ts";
/// How text output prints [`DECOY_REAL`].
const DECOY_PRINTED: &str = "src/a\\u{000A}b.ts";
/// The file [`DECOY_PRINTED`] names when its `\` is read as a separator; its
/// stored and printed names are the same.
const DECOY: &str = "src/a/u{000A}b.ts";

/// The Godot decoy project's resource a printed path is taken for, how text
/// output prints it, and the resource that printed form names with its `\`
/// read as a separator.
const GODOT_DECOY_REAL: &str = "res/d\ne.tres";
const GODOT_DECOY_PRINTED: &str = "res/d\\u{000A}e.tres";
const GODOT_DECOY: &str = "res/d/u{000A}e.tres";

/// A Vue component in a directory whose name holds a line feed. The
/// component's qualified name is `{stored path}::Button`.
const COMPONENT: &str = "src/x\ny/Button.vue";
/// The directory of [`COMPONENT`], raw.
const COMPONENT_DIRECTORY: &str = "x\ny";
/// The qualified name of [`COMPONENT`]'s component as text output writes it.
const COMPONENT_QUALIFIED: &str = "src/x\\u{000A}y/Button.vue::Button";
/// A second definition of the component, so an answer heads each one.
const OTHER_COMPONENT: &str = "src/other/Button.vue";
/// The source of both components.
const COMPONENT_SOURCE: &str = "<template>\n  <button>{{ label }}</button>\n</template>\n<script setup lang=\"ts\">\ndefineProps<{ label: string }>()\n</script>\n";

/// A directory of the unreadable-file projects, holding [`LOCKED_FILE`]; it
/// is made one that cannot be listed, or one that can be listed but not
/// searched.
static LOCKED_DIRECTORY: Name = other("src/k\u{1b}[2Jl", "k\\u{001B}[2Jl");
/// The source file in [`LOCKED_DIRECTORY`].
const LOCKED_FILE: &str = "src/k\u{1b}[2Jl/inner.ts";

impl Name {
    /// The stored file name, raw.
    fn file_name(&self) -> &'static str {
        self.stored
            .rsplit_once('/')
            .map_or(self.stored, |(_, name)| name)
    }

    /// The stored path as text output prints it: the file name escaped, in
    /// its directory, whose name holds no control character.
    fn printed(&self) -> String {
        match self.stored.rsplit_once('/') {
            Some((directory, _)) => format!("{directory}/{}", self.escaped),
            None => self.escaped.to_string(),
        }
    }
}

/// Whether `answer`, given [`DECOY_PRINTED`] in the decoy project, names the
/// file the path was printed for, by its code or its callers and callees, or
/// lists both files by path; the decoy's code may show only beside the real
/// file's.
fn names_the_file_or_both(answer: &str) -> bool {
    let real = answer.contains("realCallee") || answer.contains("realCaller");
    let decoy = answer.contains("decoyCallee") || answer.contains("decoyCaller");
    let listed = |path: &str| {
        answer
            .lines()
            .any(|line| line.trim().trim_start_matches("- ") == path)
    };
    real || (!decoy && listed(DECOY_PRINTED) && listed(DECOY))
}

/// The file whose function calls the function of `NAMES[index]`.
fn caller(index: usize) -> &'static Name {
    &NAMES[(index + NAMES.len() - 1) % NAMES.len()]
}

/// The file whose function the function of `NAMES[index]` calls.
fn callee(index: usize) -> &'static Name {
    &NAMES[(index + 1) % NAMES.len()]
}

fn all_names() -> Vec<&'static Name> {
    NAMES.iter().collect()
}

/// The names of every project.
fn every_name() -> impl Iterator<Item = &'static Name> {
    NAMES
        .iter()
        .chain(std::iter::once(&ROOT_LINE_FEED))
        .chain(&GODOT)
        .chain(&COLLAPSED)
}

/// Whether text output writes `c` as `\u{XXXX}`.
fn is_escaped(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00..=0x1F
            | 0x7F..=0x9F
            | 0x061C
            | 0x200E
            | 0x200F
            | 0x2028
            | 0x2029
            | 0x202A..=0x202E
            | 0x2066..=0x2069
    )
}

/// The start of `text`, quoted with its control characters escaped, so a
/// failure message prints it safely.
fn excerpt(text: &str) -> String {
    let cut: String = text.chars().take(EXCERPT_CHARS).collect();
    let more = if cut.len() < text.len() { " …" } else { "" };
    format!("{cut:?}{more}")
}

/// A new directory under the system temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "cg-ccn-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path.canonicalize().expect("canonical scratch path")),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create {}: {error}", path.display()),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Paths whose permissions a test changed, given their old ones back on
/// drop, so the scratch directory holding them can be removed.
#[derive(Default)]
struct Locked(Vec<(PathBuf, u32)>);

impl Locked {
    /// Give `path` the permission bits `mode`.
    fn set(&mut self, path: &Path, mode: u32) {
        let old = fs::metadata(path)
            .expect("stat a path to lock")
            .permissions();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("change a mode");
        self.0.push((path.to_path_buf(), old.mode()));
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        for (path, mode) in self.0.drain(..).rev() {
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(mode));
        }
    }
}

/// Whether permissions stop this process: `chmod 000` does not stop root, so
/// a check that needs an unreadable file says it is skipped.
fn permissions_bind() -> bool {
    // SAFETY: `geteuid` only reads the calling process's effective user id.
    let root = unsafe { libc::geteuid() } == 0;
    if root {
        eprintln!("skipped: running as root, which a `chmod 000` file does not stop");
    }
    !root
}

/// What a finished command printed.
struct Printed {
    stdout: String,
    stderr: String,
}

/// An indexed project whose files are [`NAMES`], and the environment every
/// child runs in.
struct Project {
    scratch: Scratch,
    root: PathBuf,
    runs: AtomicU32,
}

impl Project {
    /// A project of `files`, each a project-relative path and its content,
    /// not indexed yet.
    fn new(files: &[(&str, String)]) -> Self {
        let scratch = Scratch::new();
        let root = scratch.0.join("project");
        fs::create_dir_all(&root).expect("create the project");
        fs::create_dir(scratch.0.join("home")).expect("create the home directory");
        for (path, content) in files {
            let path = root.join(path);
            let directory = path.parent().expect("a project file has a directory");
            fs::create_dir_all(directory).expect("create a project directory");
            fs::write(path, content).expect("write a project file");
        }
        Self {
            scratch,
            root,
            runs: AtomicU32::new(0),
        }
    }

    /// A project of the files of [`NAMES`] but `skip`, not indexed yet.
    fn of_names(skip: &[&Name]) -> Self {
        Self::of(
            NAMES
                .iter()
                .filter(|name| !skip.iter().any(|skipped| skipped.stored == name.stored)),
        )
    }

    /// A project of the files of `names`, each defining its function, which
    /// calls the one it names, not indexed yet.
    fn of<'a>(names: impl Iterator<Item = &'a Name>) -> Self {
        let files: Vec<(&str, String)> = names
            .map(|name| {
                let source = format!(
                    "export function {}(depth: number): number {{\n  return depth > 0 ? {}(depth - 1) : 0;\n}}\n",
                    name.function, name.calls
                );
                (name.stored, source)
            })
            .collect();
        Self::new(&files)
    }

    /// The project of [`NAMES`]: create the files, index them, and check that
    /// the index stores each name exactly.
    fn indexed() -> Self {
        Self::indexed_with(&[])
    }

    /// The project of [`NAMES`] and `more`, indexed: [`Project::indexed`]
    /// with more files.
    fn indexed_with(more: &[&'static Name]) -> Self {
        let names: Vec<&Name> = NAMES.iter().chain(more.iter().copied()).collect();
        let project = Self::of(names.iter().copied());
        project.run(&["init", project.root_arg()]);
        let mut expected: Vec<String> = names.iter().map(|name| name.stored.to_string()).collect();
        expected.sort();
        assert_eq!(
            project.stored_paths(),
            expected,
            "the index stores each name exactly"
        );
        project
    }

    /// The Godot project of [`GODOT`], indexed.
    fn godot() -> Self {
        let resource = "[gd_resource type=\"Resource\" format=3]\n\n[resource]\n";
        let data = r#"[gd_resource type="Resource" format=3]

[ext_resource type="Resource" path="res://res/referenced.tres" id="1"]
[ext_resource type="Resource" path="res://missing/ghost.tres" id="2"]

[resource]
linked = ExtResource("1")
ghost = ExtResource("2")
"#;
        let scene = r#"[gd_scene load_steps=2 format=3]

[ext_resource type="Script" path="res://player.gd" id="1"]

[node name="Root" type="Button"]
script = ExtResource("1")
"#;
        let files = [
            (
                "project.godot",
                "config_version=5\n\n[application]\n\nconfig/name=\"Escapes\"\n",
            ),
            (
                "player.gd",
                "extends Button\n\nfunc _on_pressed():\n\tpass\n",
            ),
            ("res/referenced.tres", resource),
            (GODOT[0].stored, data),
            (GODOT[1].stored, resource),
            (GODOT[2].stored, scene),
            (GODOT[3].stored, scene),
        ];
        let files: Vec<(&str, String)> = files
            .iter()
            .map(|&(path, content)| (path, content.to_string()))
            .collect();
        let project = Self::new(&files);
        project.run(&["init", project.root_arg()]);
        project.assert_stores(&GODOT);
        project
    }

    /// The decoy project, indexed: [`DECOY_REAL`] and [`DECOY`] each define
    /// `target`, the first with `realCallee` and `realCaller` beside it, the
    /// second with `decoyCallee` and `decoyCaller`.
    fn decoy() -> Self {
        let source = |callee: &str, caller: &str, value: u32| {
            format!(
                "export function target(): number {{\n  return {callee}();\n}}\nexport function {callee}(): number {{\n  return {value};\n}}\nexport function {caller}(): number {{\n  return target();\n}}\n"
            )
        };
        let project = Self::new(&[
            (DECOY_REAL, source("realCallee", "realCaller", 1111)),
            (DECOY, source("decoyCallee", "decoyCaller", 2222)),
        ]);
        project.run(&["init", project.root_arg()]);
        let mut expected = vec![DECOY_REAL.to_string(), DECOY.to_string()];
        expected.sort();
        assert_eq!(project.stored_paths(), expected, "the index stores both");
        project
    }

    /// A Godot project holding [`GODOT_DECOY_REAL`] and [`GODOT_DECOY`],
    /// indexed.
    fn godot_decoy() -> Self {
        let resource = "[gd_resource type=\"Resource\" format=3]\n\n[resource]\n".to_string();
        let project = Self::new(&[
            (
                "project.godot",
                "config_version=5\n\n[application]\n\nconfig/name=\"Decoy\"\n".to_string(),
            ),
            (GODOT_DECOY_REAL, resource.clone()),
            (GODOT_DECOY, resource),
        ]);
        project.run(&["init", project.root_arg()]);
        let stored = project.stored_paths();
        for path in [GODOT_DECOY_REAL, GODOT_DECOY] {
            assert!(
                stored.iter().any(|stored| stored == path),
                "the index stores {path:?}: {stored:?}"
            );
        }
        project
    }

    /// The index stores each of `names` exactly.
    #[track_caller]
    fn assert_stores(&self, names: &[Name]) {
        let stored = self.stored_paths();
        for name in names {
            assert!(
                stored.iter().any(|path| path == name.stored),
                "the index stores {:?} exactly: {stored:?}",
                name.stored
            );
        }
    }

    fn root_arg(&self) -> &str {
        self.root.to_str().expect("the scratch path is UTF-8")
    }

    /// `files.path` of every indexed file, read with `immutable=1`: no lock,
    /// and no `-wal` or `-shm` beside the index.
    fn stored_paths(&self) -> Vec<String> {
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
        let connection = Connection::open_with_flags(
            &uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .expect("open the index");
        let mut statement = connection
            .prepare("SELECT path FROM files ORDER BY path")
            .expect("prepare the files query");
        statement
            .query_map([], |row| row.get(0))
            .expect("query the files")
            .collect::<Result<_, _>>()
            .expect("read the files")
    }

    /// The built binary with no inherited index directory, config, tool list
    /// or log filter; its own home and registries; no daemon and no watcher.
    fn command(&self) -> Command {
        let scratch = &self.scratch.0;
        let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
        command
            .env_remove("CODEGRAPH_DIR")
            .env_remove("APP_CONFIG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("RUST_LOG")
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", scratch.join("home"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", scratch.join("mcp-registry"))
            .env("CODEGRAPH_HTTP_REGISTRY_DIR", scratch.join("http-registry"))
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1");
        command
    }

    /// Run `codegraph <args>`; it must exit 0 within [`ANSWER_WITHIN`].
    #[track_caller]
    fn run(&self, args: &[&str]) -> Printed {
        let what = self.describe(args);
        let (status, printed) = self.finish(args);
        assert!(
            status.success(),
            "{what}: {status}\nstdout: {}\nstderr: {}",
            excerpt(&printed.stdout),
            excerpt(&printed.stderr)
        );
        printed
    }

    /// Run `codegraph <args>` to its end within [`ANSWER_WITHIN`]. Its output
    /// goes to files, so no pipe fills while it runs.
    #[track_caller]
    fn finish(&self, args: &[&str]) -> (ExitStatus, Printed) {
        let what = self.describe(args);
        let serial = self.runs.fetch_add(1, Ordering::Relaxed);
        let stdout_path = self.scratch.0.join(format!("run-{serial}.stdout"));
        let stderr_path = self.scratch.0.join(format!("run-{serial}.stderr"));
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::null())
            .stdout(File::create(&stdout_path).expect("create the stdout file"))
            .stderr(File::create(&stderr_path).expect("create the stderr file"))
            .spawn()
            .unwrap_or_else(|error| panic!("{what}: spawn: {error}"));
        let deadline = Instant::now() + ANSWER_WITHIN;
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll the command") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{what}: still running after {ANSWER_WITHIN:?}");
            }
            thread::sleep(Duration::from_millis(10));
        };
        let read = |path: &Path| {
            String::from_utf8_lossy(&fs::read(path).expect("read the command's output"))
                .into_owned()
        };
        let printed = Printed {
            stdout: read(&stdout_path),
            stderr: read(&stderr_path),
        };
        (status, printed)
    }

    /// `codegraph <args>` for a report: the project as `<project>`, control
    /// characters escaped.
    fn describe(&self, args: &[&str]) -> String {
        let shown: Vec<String> = args
            .iter()
            .map(|arg| {
                if *arg == self.root_arg() {
                    "<project>".to_string()
                } else {
                    arg.escape_debug().to_string()
                }
            })
            .collect();
        format!("codegraph {}", shown.join(" "))
    }

    /// Append a line to every file of [`NAMES`], so each differs from its
    /// indexed state.
    fn edit_files(&self) {
        self.edit(&NAMES);
    }

    /// Append a line to each of `names`, so each differs from its indexed
    /// state.
    fn edit(&self, names: &[Name]) {
        for name in names {
            OpenOptions::new()
                .append(true)
                .open(self.root.join(name.stored))
                .and_then(|mut file| file.write_all(b"// edited\n"))
                .expect("edit a project file");
        }
    }

    /// Run a text command: standard output must name each of `expected`
    /// escaped, and standard error no name raw. Returns standard output.
    fn text(&self, report: &mut Report, args: &[&str], expected: &[&Name]) -> String {
        self.text_and_stderr(report, args, expected, &[])
    }

    /// [`Project::text`], with standard error expected to name each of
    /// `on_stderr` escaped.
    fn text_and_stderr(
        &self,
        report: &mut Report,
        args: &[&str],
        expected: &[&Name],
        on_stderr: &[&Name],
    ) -> String {
        let printed = self.run(args);
        let what = self.describe(args);
        report.text(&what, &printed.stdout, expected);
        report.stderr(&what, &printed.stderr, on_stderr);
        printed.stdout
    }

    /// Run a `--json` command whose `output` field holds the MCP tool's
    /// Markdown, and check that field as text.
    fn markdown_in_json(&self, report: &mut Report, args: &[&str], expected: &[&Name]) {
        let printed = self.run(args);
        let what = format!("{} .output", self.describe(args));
        match serde_json::from_str::<Value>(&printed.stdout) {
            Ok(envelope) => {
                let markdown = envelope["output"].as_str().unwrap_or_default();
                report.text(&what, markdown, expected);
            }
            Err(error) => report.add(&what, &[format!("not JSON: {error}")], &printed.stdout),
        }
        report.stderr(&what, &printed.stderr, &[]);
    }

    /// Run a JSON command, checked by [`Report::json`].
    fn json(&self, report: &mut Report, args: &[&str], expected: &[&Name], markdown: &[&str]) {
        let printed = self.run(args);
        let what = self.describe(args);
        report.json(&what, &printed.stdout, expected, markdown);
        report.stderr(&what, &printed.stderr, &[]);
    }

    /// Run `node --json` or `explore --json`, checked by
    /// [`Report::envelope`].
    fn envelope(&self, report: &mut Report, args: &[&str], expected: &[&Name]) {
        let printed = self.run(args);
        let what = self.describe(args);
        report.envelope(&what, &printed.stdout, args, expected);
        report.stderr(&what, &printed.stderr, &[]);
    }

    /// Run a text command whose path argument `name` takes the printed form
    /// in `given` and the stored one in `stored`: the first must answer as
    /// text, and as the second does once the second's echo of the argument
    /// is printed too.
    fn reads_back(&self, report: &mut Report, given: &[&str], stored: &[&str], name: &Name) {
        let answer = self.run(given).stdout;
        let expected = self
            .run(stored)
            .stdout
            .replace(name.stored, &name.printed());
        let what = self.describe(given);
        report.text(&what, &answer, &[]);
        report.same(&what, &answer, &expected);
    }

    /// [`Project::reads_back`] for a JSON command, which answers with the
    /// stored name either way.
    fn reads_back_json(&self, report: &mut Report, given: &[&str], stored: &[&str]) {
        let answer = self.run(given).stdout;
        let expected = self.run(stored).stdout;
        report.same(&self.describe(given), &answer, &expected);
    }

    /// Put a link at `name` to a new `chmod 000` file outside the project,
    /// in place of any file there.
    fn link_unreadable(&self, locked: &mut Locked, name: &Name) {
        let outside = self.scratch.0.join("outside");
        fs::create_dir_all(&outside).expect("create a directory outside the project");
        let secret = outside.join("secret.ts");
        fs::write(&secret, "export const secret = 1;\n").expect("write the outside file");
        locked.set(&secret, 0o000);
        let link = self.root.join(name.stored);
        let _ = fs::remove_file(&link);
        symlink(&secret, &link).expect("link to the outside file");
    }

    /// Mark the index as built by the previous extraction version, so the
    /// next `sync` upgrades it from source.
    fn stage_outdated(&self) {
        let paths = IndexPaths::resolve(&self.root, None).expect("resolve the index paths");
        let (sequence, phase) = (100, "current");
        let version = CURRENT_EXTRACTION_VERSION - 1;
        let identity = paths.project_identity();
        let checksum = checksum_hex(sequence, CURRENT_STORAGE_PROTOCOL, version, phase, identity);
        let slot = json!({
            "sequence": sequence,
            "storageProtocol": CURRENT_STORAGE_PROTOCOL,
            "extractionVersion": version,
            "phase": phase,
            "projectIdentity": identity,
            "checksum": checksum,
        });
        let [first, second] = paths.state_slots();
        fs::write(first, format!("{slot}\n")).expect("write the state slot");
        let _ = fs::remove_file(second);
    }

    /// Run a command that meets an unreadable `name`, whatever its exit
    /// status, checked by [`Report::unreadable`].
    fn unreadable(&self, report: &mut Report, args: &[&str], name: &Name) {
        let (status, printed) = self.finish(args);
        let what = format!("{} ({status})", self.describe(args));
        report.unreadable(&what, &printed, name);
    }
}

/// The answers that print a stored name wrongly, reported together, so one
/// run shows every surface that does.
#[derive(Default)]
struct Report {
    problems: Vec<String>,
}

impl Report {
    fn add(&mut self, what: &str, problems: &[String], answer: &str) {
        if !problems.is_empty() {
            self.problems.push(format!(
                "{what}: {}\n    printed {}",
                problems.join("; "),
                excerpt(answer)
            ));
        }
    }

    /// A text answer holds no code point of the escaped set but the line
    /// feeds and tabs of its layout, no raw name, and the escaped form of each
    /// of `expected`.
    fn text(&mut self, what: &str, answer: &str, expected: &[&Name]) {
        let raw: BTreeSet<String> = answer
            .chars()
            .filter(|&c| is_escaped(c) && c != '\n' && c != '\t')
            .map(|c| format!("U+{:04X}", u32::from(c)))
            .collect();
        let mut problems = Vec::new();
        if !raw.is_empty() {
            problems.push(format!("raw {}", Vec::from_iter(raw).join(", ")));
        }
        problems.extend(raw_names(answer));
        problems.extend(missing(answer, expected));
        self.add(what, &problems, answer);
    }

    /// Standard error holds no raw name, and the escaped form of each of
    /// `expected`. Log lines on it may be colored, so other escape sequences
    /// are allowed there.
    fn stderr(&mut self, what: &str, stderr: &str, expected: &[&Name]) {
        let mut problems = raw_names(stderr);
        problems.extend(missing(stderr, expected));
        self.add(&format!("{what} (stderr)"), &problems, stderr);
    }

    /// A JSON answer parses, each of `expected` is a whole string in it, and
    /// no string holds an escaped name. Strings at the `markdown` pointers are
    /// a tool's rendered Markdown: text, checked as text elsewhere.
    fn json(&mut self, what: &str, answer: &str, expected: &[&Name], markdown: &[&str]) {
        let value: Value = match serde_json::from_str(answer) {
            Ok(value) => value,
            Err(error) => {
                self.add(what, &[format!("not JSON: {error}")], answer);
                return;
            }
        };
        let mut strings = Vec::new();
        json_strings(&value, String::new(), &mut strings);
        strings.retain(|(pointer, _)| !markdown.contains(&pointer.as_str()));
        let mut problems: Vec<String> = strings
            .iter()
            .filter(|(_, text)| every_name().any(|name| text.contains(name.escaped)))
            .map(|(pointer, text)| format!("{pointer} holds an escaped name: {}", excerpt(text)))
            .collect();
        problems.extend(
            expected
                .iter()
                .filter(|name| !strings.iter().any(|(_, text)| *text == name.stored))
                .map(|name| format!("no string {:?}", name.stored)),
        );
        self.add(what, &problems, answer);
    }

    /// `answer` is the envelope `node --json` and `explore --json` print:
    /// it passes [`Report::json`] with its `output` as Markdown and no name
    /// expected, as it holds none the index stores; its keys are `command`,
    /// `query`, `output` and `isError` alone; `command` and `query` are the
    /// subcommand and the argument `args` gave, `isError` is false; and
    /// `output` passes [`Report::text`] for `expected`.
    fn envelope(&mut self, what: &str, answer: &str, args: &[&str], expected: &[&Name]) {
        self.json(what, answer, &[], &["/output"]);
        let Ok(envelope) = serde_json::from_str::<Value>(answer) else {
            return;
        };
        let keys: BTreeSet<&str> = envelope
            .as_object()
            .map(|fields| fields.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let mut problems = Vec::new();
        if keys != BTreeSet::from(["command", "isError", "output", "query"]) {
            problems.push(format!("keys {keys:?}"));
        }
        for (key, given) in [("command", args[0]), ("query", args[1])] {
            if envelope[key] != given {
                problems.push(format!("{key} is not {}", excerpt(given)));
            }
        }
        if envelope["isError"].as_bool() != Some(false) {
            problems.push("isError is not false".to_string());
        }
        self.add(what, &problems, answer);
        let output = envelope["output"].as_str().unwrap_or_default();
        self.text(&format!("{what} .output"), output, expected);
    }

    /// `answer` is `expected`.
    fn same(&mut self, what: &str, answer: &str, expected: &str) {
        if answer != expected {
            let problem = format!("answers otherwise than {}", excerpt(expected));
            self.add(what, &[problem], answer);
        }
    }

    /// `answer` holds `needle`.
    fn require(&mut self, what: &str, answer: &str, needle: &str) {
        if !answer.contains(needle) {
            self.add(what, &[format!("no {needle:?}")], answer);
        }
    }

    /// `answer`, given [`DECOY_PRINTED`] in the decoy project, passes
    /// [`names_the_file_or_both`].
    fn decoy(&mut self, what: &str, answer: &str) {
        if !names_the_file_or_both(answer) {
            let problem = format!("names neither {DECOY_PRINTED} nor both files");
            self.add(what, &[problem], answer);
        }
    }

    /// `answer` passes [`Report::text`], and names [`COMPONENT`]'s component
    /// by its escaped qualified name, its directory never raw: a line feed
    /// is layout to [`Report::text`].
    fn component(&mut self, what: &str, answer: &str) {
        self.text(what, answer, &[]);
        let mut problems = Vec::new();
        if answer.contains(COMPONENT_DIRECTORY) {
            problems.push(format!("raw directory {COMPONENT_DIRECTORY:?}"));
        }
        if !answer.contains(COMPONENT_QUALIFIED) {
            problems.push(format!("no {COMPONENT_QUALIFIED}"));
        }
        self.add(what, &problems, answer);
    }

    /// A command that met an unreadable `name` names it escaped, on standard
    /// output or error, and never raw. The `Error:` text a failing command
    /// ends with is one line: it holds no code point of the escaped set at
    /// all. Standard output passes [`Report::text`].
    fn unreadable(&mut self, what: &str, printed: &Printed, name: &Name) {
        let mut problems = Vec::new();
        if let Some(at) = printed.stderr.rfind("Error: ") {
            let error = printed.stderr[at..].trim_end_matches('\n');
            let raw: BTreeSet<String> = error
                .chars()
                .filter(|&c| is_escaped(c))
                .map(|c| format!("U+{:04X}", u32::from(c)))
                .collect();
            if !raw.is_empty() {
                let raw = Vec::from_iter(raw).join(", ");
                problems.push(format!("the error text holds raw {raw}"));
            }
        }
        for (stream, text) in [("stdout", &printed.stdout), ("stderr", &printed.stderr)] {
            if text.contains(name.file_name()) {
                problems.push(format!(
                    "{stream} holds the raw name {:?}",
                    name.file_name()
                ));
            }
        }
        if !printed.stdout.contains(name.escaped) && !printed.stderr.contains(name.escaped) {
            problems.push(format!("no {}", name.escaped));
        }
        self.add(what, &problems, &printed.stderr);
        self.text(&format!("{what} (stdout)"), &printed.stdout, &[]);
    }

    #[track_caller]
    fn assert_clean(&self, surface: &str) {
        assert!(
            self.problems.is_empty(),
            "{surface}: {} answer(s) print stored names wrongly:\n{}",
            self.problems.len(),
            self.problems.join("\n")
        );
    }
}

/// One problem for each name `text` holds raw.
fn raw_names(text: &str) -> Vec<String> {
    every_name()
        .filter(|name| text.contains(name.file_name()))
        .map(|name| format!("raw name {:?}", name.file_name()))
        .collect()
}

/// One problem for each of `expected` whose escaped form `text` lacks.
fn missing(text: &str, expected: &[&Name]) -> Vec<String> {
    expected
        .iter()
        .filter(|name| !text.contains(name.escaped))
        .map(|name| format!("no {}", name.escaped))
        .collect()
}

/// Every string in `value`, object keys included, with its JSON pointer.
fn json_strings<'a>(value: &'a Value, pointer: String, strings: &mut Vec<(String, &'a str)>) {
    match value {
        Value::String(text) => strings.push((pointer, text)),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                json_strings(item, format!("{pointer}/{index}"), strings);
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                let child = format!("{pointer}/{key}");
                strings.push((format!("{child} (key)"), key));
                json_strings(item, child, strings);
            }
        }
        _ => {}
    }
}

/// The text items of a `tools/call` result, joined by line feeds.
fn result_text(result: &Value) -> String {
    result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A `serve --mcp` session pinned to the project, over line-delimited
/// JSON-RPC: a thread forwards its stdout lines, and its stderr goes to a
/// file.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr_log: PathBuf,
    next_id: i64,
}

impl Session {
    /// Start a session and initialize it.
    fn start(project: &Project) -> Self {
        let stderr_log = project.scratch.0.join("session.stderr");
        let mut child = project
            .command()
            .args(["serve", "--mcp", "--no-watch", "--path", project.root_arg()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(&stderr_log).expect("create the session's stderr file"))
            .spawn()
            .expect("spawn `codegraph serve --mcp`");
        let stdout = child.stdout.take().expect("the session's stdout");
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut session = Self {
            stdin: child.stdin.take(),
            child,
            lines,
            stderr_log,
            next_id: 1,
        };
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "control-char-names", "version": "0" }
        });
        session.request("initialize", params);
        session.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        session
    }

    #[track_caller]
    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("the session's input is open");
        let sent = writeln!(stdin, "{message}").and_then(|()| stdin.flush());
        if let Err(error) = sent {
            panic!("write to the session: {error}\n{}", self.stderr_tail());
        }
    }

    /// The answer to a `method` request.
    #[track_caller]
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    let answer = serde_json::from_str::<Value>(&line)
                        .ok()
                        .filter(|answer| answer["id"] == json!(id));
                    if let Some(answer) = answer {
                        return answer;
                    }
                }
                Err(RecvTimeoutError::Timeout) => panic!(
                    "no answer to {method} within {ANSWER_WITHIN:?}\n{}",
                    self.stderr_tail()
                ),
                Err(RecvTimeoutError::Disconnected) => panic!(
                    "the session ended before answering {method}\n{}",
                    self.stderr_tail()
                ),
            }
        }
    }

    /// The text of a successful `tools/call` of `tool`.
    #[track_caller]
    fn call(&mut self, tool: &str, arguments: Value) -> String {
        let what = format!("{tool} {}", excerpt(&arguments.to_string()));
        let answer = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let result = &answer["result"];
        assert!(
            result.is_object() && result["isError"] != json!(true),
            "{what}: the call failed: {}",
            excerpt(&answer.to_string())
        );
        result_text(result)
    }

    /// The text of a `tools/call` of `tool`, whether or not the call failed.
    #[track_caller]
    fn answer(&mut self, tool: &str, arguments: Value) -> String {
        let answer = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        result_text(&answer["result"])
    }

    /// The session's standard error once it holds `marker`; `None` when it
    /// does not within [`PENDING_WITHIN`].
    fn stderr_holding(&self, marker: &str) -> Option<String> {
        let deadline = Instant::now() + PENDING_WITHIN;
        loop {
            let stderr = String::from_utf8_lossy(&fs::read(&self.stderr_log).unwrap_or_default())
                .into_owned();
            if stderr.contains(marker) {
                return Some(stderr);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Call `tool` with `name`'s path argument in the printed form (`given`)
    /// and in the stored one (`stored`): the first must answer as text, and
    /// as the second does once the second's echo of the argument is printed
    /// too.
    fn reads_back(
        &mut self,
        report: &mut Report,
        tool: &str,
        given: Value,
        stored: Value,
        name: &Name,
    ) {
        let what = format!("{tool} {}", excerpt(&given.to_string()));
        let answer = self.call(tool, given);
        let expected = self
            .call(tool, stored)
            .replace(name.stored, &name.printed());
        report.text(&what, &answer, &[]);
        report.same(&what, &answer, &expected);
    }

    /// `codegraph_status` once it lists every file as modified. The session's
    /// start-up catch-up sync absorbs an edit made before it finishes, so the
    /// files are edited again until the edits stay pending.
    fn status_with_pending_edits(&mut self, project: &Project) -> String {
        let deadline = Instant::now() + PENDING_WITHIN;
        let pending = format!("{} modified", NAMES.len());
        loop {
            project.edit_files();
            let status = self.call("codegraph_status", json!({}));
            if status.contains(&pending) {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "the edits were not pending within {PENDING_WITHIN:?}: {}",
                excerpt(&status)
            );
            thread::sleep(Duration::from_millis(200));
        }
    }

    /// The end of the session's stderr, escaped, for a failure message.
    fn stderr_tail(&self) -> String {
        let stderr = fs::read_to_string(&self.stderr_log).unwrap_or_default();
        let tail: String = stderr
            .chars()
            .rev()
            .take(600)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("session stderr (end): {tail:?}")
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.child.try_wait().ok().flatten().is_none() {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn mcp_tools_escape_control_characters_in_stored_names() {
    let project = Project::indexed();
    let mut session = Session::start(&project);
    let mut report = Report::default();
    let all = all_names();
    for (index, name) in NAMES.iter().enumerate() {
        let function = name.function;
        let near = [name, caller(index), callee(index)];
        let answer = session.call("codegraph_search", json!({ "query": function }));
        report.text(&format!("codegraph_search {function}"), &answer, &[name]);
        let answer = session.call("codegraph_search", json!({ "query": name.file_query }));
        report.text(
            &format!("codegraph_search {}", name.file_query),
            &answer,
            &[name],
        );
        let answer = session.call("codegraph_callers", json!({ "symbol": function }));
        report.text(
            &format!("codegraph_callers {function}"),
            &answer,
            &[caller(index)],
        );
        let answer = session.call("codegraph_callees", json!({ "symbol": function }));
        report.text(
            &format!("codegraph_callees {function}"),
            &answer,
            &[callee(index)],
        );
        let answer = session.call(
            "codegraph_impact",
            json!({ "symbol": function, "depth": 4 }),
        );
        report.text(&format!("codegraph_impact {function}"), &answer, &all);
        let arguments = json!({ "symbol": function, "includeCode": true });
        let answer = session.call("codegraph_node", arguments);
        report.text(&format!("codegraph_node {function}"), &answer, &near);
        let answer = session.call("codegraph_node", json!({ "file": name.stored }));
        let what = format!("codegraph_node file {}", name.escaped);
        report.text(&what, &answer, &[name, caller(index)]);
        let arguments = json!({ "file": name.stored, "symbolsOnly": true });
        let answer = session.call("codegraph_node", arguments);
        report.text(
            &format!("{what} symbolsOnly"),
            &answer,
            &[name, caller(index)],
        );
    }
    let answer = session.call("codegraph_explore", json!({ "query": EXPLORE_QUERY }));
    report.text("codegraph_explore", &answer, &all);
    for (format, metadata) in [
        ("tree", true),
        ("tree", false),
        ("flat", true),
        ("grouped", true),
    ] {
        let arguments = json!({ "format": format, "includeMetadata": metadata });
        let answer = session.call("codegraph_files", arguments);
        let what = format!("codegraph_files {format} includeMetadata={metadata}");
        report.text(&what, &answer, &all);
    }
    let answer = session.call("codegraph_check", json!({}));
    report.text("codegraph_check", &answer, &all);
    let answer = session.call("codegraph_export", json!({}));
    report.json("codegraph_export", &answer, &all, &[]);

    // Once the files differ from the index, the pending-sync list and the
    // stale-file notes name them.
    let answer = session.status_with_pending_edits(&project);
    report.text("codegraph_status, files edited", &answer, &all);
    let answer = session.call("codegraph_explore", json!({ "query": EXPLORE_QUERY }));
    report.text("codegraph_explore, files edited", &answer, &all);
    for (index, name) in NAMES.iter().enumerate() {
        let answer = session.call("codegraph_node", json!({ "file": name.stored }));
        let what = format!("codegraph_node file {}, files edited", name.escaped);
        report.text(&what, &answer, &[name, caller(index)]);
    }
    report.assert_clean("MCP tools");
}

#[test]
fn cli_text_commands_escape_control_characters_in_stored_names() {
    let project = Project::indexed();
    let root = project.root_arg();
    let mut report = Report::default();
    let all = all_names();
    for (index, name) in NAMES.iter().enumerate() {
        let function = name.function;
        let near = [name, caller(index), callee(index)];
        let file_view = [name, caller(index)];
        project.text(&mut report, &["search", function, "-p", root], &[name]);
        project.text(
            &mut report,
            &["search", name.file_query, "-p", root],
            &[name],
        );
        project.text(&mut report, &["node", function, "-p", root], &near);
        project.text(&mut report, &["node", name.stored, "-p", root], &file_view);
        let symbols_only = ["node", name.stored, "-p", root, "--symbols-only"];
        project.text(&mut report, &symbols_only, &file_view);
        project.text(
            &mut report,
            &["callers", function, "-p", root],
            &[name, caller(index)],
        );
        project.text(
            &mut report,
            &["callees", function, "-p", root],
            &[name, callee(index)],
        );
        project.text(
            &mut report,
            &["impact", function, "-p", root, "--depth", "4"],
            &all,
        );
        project.markdown_in_json(
            &mut report,
            &["node", function, "-p", root, "--json"],
            &near,
        );
        let file_json = ["node", name.stored, "-p", root, "--json"];
        project.markdown_in_json(&mut report, &file_json, &file_view);
    }
    for format in ["tree", "flat", "grouped"] {
        project.text(
            &mut report,
            &["files", "-p", root, "--format", format],
            &all,
        );
    }
    project.text(&mut report, &["explore", EXPLORE_QUERY, "-p", root], &all);
    let explore_json = ["explore", EXPLORE_QUERY, "-p", root, "--json"];
    project.markdown_in_json(&mut report, &explore_json, &all);
    project.text(&mut report, &["context", CONTEXT_TASK, "-p", root], &all);
    project.text(&mut report, &["check", "-p", root], &all);

    // Once the files differ from the index, `status` lists them as pending,
    // reads note them as stale, and `context` warns about them on stderr.
    project.edit_files();
    project.text(&mut report, &["status", root], &all);
    project.text(&mut report, &["explore", EXPLORE_QUERY, "-p", root], &all);
    for (index, name) in NAMES.iter().enumerate() {
        project.text(
            &mut report,
            &["node", name.stored, "-p", root],
            &[name, caller(index)],
        );
    }
    let context = ["context", CONTEXT_TASK, "-p", root];
    project.text_and_stderr(&mut report, &context, &[], &all);
    report.assert_clean("CLI text commands");
}

#[test]
fn prompt_hook_text_escapes_control_characters_in_stored_names() {
    let project = Project::indexed();
    let root = project.root_arg();
    let mut report = Report::default();
    let golf = &NAMES[3];
    let call = ["prompt-hook", "--path", root, "--query", HOOK_CALL_PROMPT];
    let exploration = project.text(&mut report, &call, &[golf, caller(3)]);
    // The prompt names one symbol, so explore answers with that symbol's
    // definition and every line that uses it (upstream #3407).
    assert!(
        exploration.contains("— defined at"),
        "the hook answers {HOOK_CALL_PROMPT:?} with an exploration: {}",
        excerpt(&exploration)
    );
    let prose = ["prompt-hook", "--path", root, "--query", HOOK_PROSE_PROMPT];
    let pointers = project.text(&mut report, &prose, &all_names());
    assert!(
        pointers.contains("symbols matching this request"),
        "the hook answers {HOOK_PROSE_PROMPT:?} with a symbol-pointer hint: {}",
        excerpt(&pointers)
    );
    report.assert_clean("prompt-hook");
}

#[test]
fn json_output_keeps_the_stored_names() {
    let project = Project::indexed();
    let root = project.root_arg();
    let mut report = Report::default();
    let all = all_names();
    for (index, name) in NAMES.iter().enumerate() {
        let function = name.function;
        project.json(
            &mut report,
            &["search", function, "-p", root, "--json"],
            &[name],
            &[],
        );
        let search = ["search", name.file_query, "-p", root, "--json"];
        project.json(&mut report, &search, &[name], &[]);
        let callers = ["callers", function, "-p", root, "--json"];
        project.json(&mut report, &callers, &[name, caller(index)], &[]);
        let callees = ["callees", function, "-p", root, "--json"];
        project.json(&mut report, &callees, &[name, callee(index)], &[]);
        let impact = ["impact", function, "-p", root, "--depth", "4", "--json"];
        project.json(&mut report, &impact, &all, &[]);
        // The envelope's `output` is the file view's Markdown: it names the
        // file and the file that calls into it, escaped.
        let node = ["node", name.stored, "-p", root, "--json"];
        project.envelope(&mut report, &node, &[name, caller(index)]);
        project.json(
            &mut report,
            &["affected", name.stored, "-p", root],
            &all,
            &[],
        );
    }
    project.json(&mut report, &["files", "-p", root, "--json"], &all, &[]);
    let explore = ["explore", EXPLORE_QUERY, "-p", root, "--json"];
    project.envelope(&mut report, &explore, &all);
    let context = ["context", CONTEXT_TASK, "-p", root, "--format", "json"];
    project.json(&mut report, &context, &all, &[]);
    project.json(&mut report, &["check", "-p", root, "--json"], &all, &[]);
    project.json(&mut report, &["export", "-p", root], &all, &[]);
    project.edit_files();
    project.json(&mut report, &["status", root, "--json"], &all, &[]);
    report.assert_clean("JSON output");
}

#[test]
fn audit_text_escapes_control_characters_in_stored_names() {
    let project = Project::godot();
    let root = project.root_arg();
    let mut report = Report::default();
    let [data, orphan, scene, other_scene] = &GODOT;
    let resources = [data, orphan, scene, other_scene];
    project.text(&mut report, &["audit", "-p", root, "--orphans"], &resources);
    project.text(&mut report, &["audit", "-p", root, "--dangling"], &[data]);
    let impact = ["audit", "-p", root, "--impact", "res/referenced.tres"];
    project.text(&mut report, &impact, &[data]);
    let plan = [
        "audit",
        "-p",
        root,
        "--impact",
        "player.gd",
        "--verify-plan",
    ];
    project.text(&mut report, &plan, &[scene, other_scene]);
    let json = [
        "audit",
        "-p",
        root,
        "--orphans",
        "--dangling",
        "--impact",
        "player.gd",
        "--verify-plan",
        "--json",
    ];
    project.json(&mut report, &json, &resources, &[]);
    report.assert_clean("audit");
}

#[test]
fn index_messages_escape_control_characters_in_stored_names() {
    let mut files = vec![(
        "src/ok.ts",
        "export function okay(): number {\n  return 1;\n}\n".to_string(),
    )];
    for name in &COLLAPSED {
        files.push((name.stored, "}}}} ))) {{{{ @@@ ;;; ===\n".to_string()));
    }
    let project = Project::new(&files);
    let root = project.root_arg();
    let mut report = Report::default();
    let collapsed: Vec<&Name> = COLLAPSED.iter().collect();
    // `init`, `index` and `sync` warn on standard error about each file that
    // parses to nothing, and `status` lists the files missing their symbols.
    project.text_and_stderr(&mut report, &["init", root], &[], &collapsed);
    project.assert_stores(&COLLAPSED);
    project.text(&mut report, &["status", root], &collapsed);
    let index = ["index", "--force", root];
    project.text_and_stderr(&mut report, &index, &[], &collapsed);
    project.edit(&COLLAPSED);
    project.text_and_stderr(&mut report, &["sync", root], &[], &collapsed);

    // An index with no supported file lists the extensions it skipped.
    let (file, extension) = UNSUPPORTED;
    let unsupported = Project::new(&[(file, "plain\n".to_string())]);
    let init = ["init", unsupported.root_arg()];
    let printed = unsupported.text(&mut report, &init, &[]);
    if !printed.contains(extension) {
        let what = unsupported.describe(&init);
        report.add(&what, &[format!("no {extension}")], &printed);
    }
    report.assert_clean("index messages");
}

#[test]
fn cli_path_arguments_read_printed_paths_back() {
    // A stored path that starts with a line feed reads back as the others do.
    let project = Project::indexed_with(&[&ROOT_LINE_FEED]);
    let names: Vec<&Name> = NAMES
        .iter()
        .chain(std::iter::once(&ROOT_LINE_FEED))
        .collect();
    let root = project.root_arg();
    let mut report = Report::default();
    let flat = ["files", "-p", root, "--format", "flat"];
    let listing = project.text(&mut report, &flat, &names);
    for name in names.iter().copied() {
        let function = name.function;
        let printed = name.printed();
        let given = printed.as_str();
        let stored = name.stored;
        report.require("codegraph files --format flat", &listing, given);
        let search = project.run(&["search", function, "-p", root]).stdout;
        report.require(&format!("codegraph search {function}"), &search, given);
        let (given_range, stored_range) = (format!("{given}:1-2"), format!("{stored}:1-2"));
        for (given, stored) in [
            (given, stored),
            (given_range.as_str(), stored_range.as_str()),
        ] {
            let read = |path| ["node", path, "-p", root];
            project.reads_back(&mut report, &read(given), &read(stored), name);
        }
        let pin = |path| ["node", function, "-f", path, "-p", root];
        project.reads_back(&mut report, &pin(given), &pin(stored), name);
        for command in ["callers", "callees", "impact"] {
            let narrowed = |path| [command, function, "--file", path, "-p", root];
            project.reads_back(&mut report, &narrowed(given), &narrowed(stored), name);
        }
        for flag in ["--filter", "--pattern"] {
            let listed = |path| ["files", "-p", root, flag, path, "--format", "flat"];
            project.reads_back(&mut report, &listed(given), &listed(stored), name);
        }
        let affected = |path| ["affected", path, "-p", root];
        project.reads_back_json(&mut report, &affected(given), &affected(stored));
        let tests = |glob| ["affected", stored, "-p", root, "--filter", glob];
        project.reads_back_json(&mut report, &tests(given), &tests(stored));
        for query in [given, given_range.as_str()] {
            let answer = project.text(&mut report, &["explore", query, "-p", root], &[name]);
            let what = format!("codegraph explore {query}");
            report.require(&what, &answer, "1 file pinned from the query.");
        }
    }
    // A printed path that names no file is shown as the query wrote it.
    let nowhere = "src/zz\\u{000A}q.ts";
    let answer = project.text(&mut report, &["explore", nowhere, "-p", root], &[]);
    let what = format!("codegraph explore {nowhere}");
    report.require(&what, &answer, &format!("`{nowhere}`"));
    report.assert_clean("CLI path arguments");
}

#[test]
fn mcp_path_arguments_read_printed_paths_back() {
    let project = Project::indexed();
    let mut session = Session::start(&project);
    let mut report = Report::default();
    for name in &NAMES {
        let function = name.function;
        let printed = name.printed();
        let given = printed.as_str();
        let stored = name.stored;
        let search = session.call("codegraph_search", json!({ "query": function }));
        report.require(&format!("codegraph_search {function}"), &search, given);
        let (given_range, stored_range) = (format!("{given}:1-2"), format!("{stored}:1-2"));
        for (given, stored) in [
            (given, stored),
            (given_range.as_str(), stored_range.as_str()),
        ] {
            let read = |path| json!({ "file": path });
            session.reads_back(
                &mut report,
                "codegraph_node",
                read(given),
                read(stored),
                name,
            );
        }
        let pin = |path| json!({ "symbol": function, "file": path, "includeCode": true });
        session.reads_back(&mut report, "codegraph_node", pin(given), pin(stored), name);
        for tool in ["codegraph_callers", "codegraph_callees", "codegraph_impact"] {
            let narrowed = |path| json!({ "symbol": function, "file": path });
            session.reads_back(&mut report, tool, narrowed(given), narrowed(stored), name);
        }
        for field in ["path", "pattern"] {
            let listed = |path| json!({ field: path, "format": "flat" });
            session.reads_back(
                &mut report,
                "codegraph_files",
                listed(given),
                listed(stored),
                name,
            );
        }
        for query in [given, given_range.as_str()] {
            let answer = session.call("codegraph_explore", json!({ "query": query }));
            let what = format!("codegraph_explore {query}");
            report.text(&what, &answer, &[name]);
            report.require(&what, &answer, "1 file pinned from the query.");
        }
    }
    report.assert_clean("MCP path arguments");
}

#[test]
fn a_printed_path_never_names_a_decoy_alone() {
    let project = Project::decoy();
    let root = project.root_arg();
    let mut report = Report::default();
    let search = project.run(&["search", "realCallee", "-p", root]).stdout;
    report.require("codegraph search realCallee", &search, DECOY_PRINTED);
    let range = format!("{DECOY_PRINTED}:1-3");
    let cli: [&[&str]; 8] = [
        &["node", DECOY_PRINTED],
        &["node", &range],
        &["node", "target", "-f", DECOY_PRINTED],
        &["callers", "target", "--file", DECOY_PRINTED],
        &["callees", "target", "--file", DECOY_PRINTED],
        &["impact", "target", "--file", DECOY_PRINTED],
        &["explore", &range],
        &["explore", DECOY_PRINTED],
    ];
    for command in cli {
        let args = [command, &["-p", root]].concat();
        let answer = project.run(&args).stdout;
        let what = project.describe(&args);
        report.text(&what, &answer, &[]);
        report.decoy(&what, &answer);
    }
    let mut session = Session::start(&project);
    let narrowed = json!({ "symbol": "target", "file": DECOY_PRINTED });
    let mcp = [
        ("codegraph_node", json!({ "file": DECOY_PRINTED })),
        ("codegraph_node", json!({ "file": range })),
        (
            "codegraph_node",
            json!({ "symbol": "target", "file": DECOY_PRINTED, "includeCode": true }),
        ),
        ("codegraph_callers", narrowed.clone()),
        ("codegraph_callees", narrowed.clone()),
        ("codegraph_impact", narrowed),
        ("codegraph_explore", json!({ "query": range })),
        ("codegraph_explore", json!({ "query": DECOY_PRINTED })),
    ];
    for (tool, arguments) in mcp {
        let what = format!("{tool} {}", excerpt(&arguments.to_string()));
        let answer = session.call(tool, arguments);
        report.text(&what, &answer, &[]);
        report.decoy(&what, &answer);
    }
    report.assert_clean("a printed path beside a decoy");
}

#[test]
fn audit_path_arguments_read_printed_paths_back() {
    let project = Project::godot();
    let root = project.root_arg();
    let mut report = Report::default();
    let data = &GODOT[0];
    let printed = data.printed();
    let given = printed.as_str();
    let resources: Vec<&Name> = GODOT.iter().collect();
    let orphans = project.text(&mut report, &["audit", "-p", root, "--orphans"], &resources);
    report.require("codegraph audit --orphans", &orphans, given);
    let impact = |path| ["audit", "-p", root, "--impact", path];
    project.text(&mut report, &impact(given), &[data]);
    let plan = ["audit", "-p", root, "--impact", given, "--verify-plan"];
    let answer = project.text(&mut report, &plan, &[data]);
    report.require(
        &project.describe(&plan),
        &answer,
        &format!("verify-plan for {given}:"),
    );
    let impact_json = |path| ["audit", "-p", root, "--impact", path, "--json"];
    project.reads_back_json(&mut report, &impact_json(given), &impact_json(data.stored));
    // A printed path that names nothing is still read with its escapes.
    let nowhere = impact_json("res/no\\u{000A}where.tres");
    project.reads_back_json(&mut report, &nowhere, &impact_json("res/no\nwhere.tres"));
    for flag in ["--include", "--exclude"] {
        let kept = |path| ["audit", "-p", root, "--orphans", flag, path];
        project.reads_back(&mut report, &kept(given), &kept(data.stored), data);
    }

    // Beside the resource the printed path names with its `\` read as a
    // separator, `--impact` names neither alone: it stops, naming both.
    let decoy = Project::godot_decoy();
    let root = decoy.root_arg();
    for json in [false, true] {
        let mut args = vec!["audit", "-p", root, "--impact", GODOT_DECOY_PRINTED];
        if json {
            args.push("--json");
        }
        let what = decoy.describe(&args);
        let (status, printed) = decoy.finish(&args);
        if status.success() {
            report.add(&what, &["exits 0".to_string()], &printed.stdout);
        }
        report.stderr(&what, &printed.stderr, &[]);
        for path in [GODOT_DECOY_PRINTED, GODOT_DECOY] {
            report.require(&format!("{what} (stderr)"), &printed.stderr, path);
        }
    }
    report.assert_clean("audit path arguments");
}

#[test]
fn explore_names_the_files_a_printed_path_set_aside_escaped() {
    // Four files share the basename `m<ESC>n.ts`; one defines the symbol the
    // query names, so the printed basename pins it and sets the others aside.
    let files: Vec<(String, String)> = ["p", "q", "r", "s"]
        .iter()
        .map(|dir| {
            let function = if *dir == "p" {
                "wantedTarget"
            } else {
                "otherTarget"
            };
            let source = format!("export function {function}(): number {{\n  return 1;\n}}\n");
            (format!("src/{dir}/m\u{1b}n.ts"), source)
        })
        .collect();
    let files: Vec<(&str, String)> = files
        .iter()
        .map(|(path, source)| (path.as_str(), source.clone()))
        .collect();
    let project = Project::new(&files);
    let root = project.root_arg();
    project.run(&["init", root]);
    let mut report = Report::default();
    let explore = ["explore", "m\\u{001B}n.ts wantedTarget", "-p", root];
    let answer = project.text(&mut report, &explore, &[]);
    let what = project.describe(&explore);
    report.require(&what, &answer, "#### src/p/m\\u{001B}n.ts");
    report.require(&what, &answer, "Not pinned: 3 other `m\\u{001B}n.ts` files");
    report.assert_clean("explore set-aside note");
}

#[test]
fn definition_headings_escape_the_stored_path_a_qualified_name_holds() {
    let mut report = Report::default();
    // With two definitions an answer heads each one; with one, the CLI still
    // heads its answer with the definition, and MCP lists the component and
    // its file as two.
    for paths in [&[COMPONENT, OTHER_COMPONENT][..], &[COMPONENT]] {
        let files: Vec<(&str, String)> = paths
            .iter()
            .map(|&path| (path, COMPONENT_SOURCE.to_string()))
            .collect();
        let project = Project::new(&files);
        let root = project.root_arg();
        project.run(&["init", root]);
        let stored = project.stored_paths();
        assert!(
            stored.iter().any(|path| path == COMPONENT),
            "the index stores {COMPONENT:?}: {stored:?}"
        );
        let definitions = format!("{} component(s)", paths.len());
        for command in ["callers", "callees", "impact"] {
            let args = [command, "Button", "-p", root];
            let answer = project.run(&args).stdout;
            let what = format!("{}, {definitions}", project.describe(&args));
            report.component(&what, &answer);
        }
        let mut session = Session::start(&project);
        for tool in ["codegraph_callers", "codegraph_callees", "codegraph_impact"] {
            let answer = session.call(tool, json!({ "symbol": "Button" }));
            report.component(&format!("{tool} Button, {definitions}"), &answer);
        }
    }
    report.assert_clean("definition headings");
}

#[test]
fn cli_names_an_unreadable_file_escaped() {
    if !permissions_bind() {
        return;
    }
    let mut report = Report::default();
    let [line_feed, escape, ..] = &NAMES;
    // `init` meets a `chmod 000` file, and a link to one outside the project.
    {
        let project = Project::of_names(&[]);
        let mut locked = Locked::default();
        locked.set(&project.root.join(escape.stored), 0o000);
        project.unreadable(&mut report, &["init", project.root_arg()], escape);
    }
    {
        let project = Project::of_names(&[line_feed]);
        let mut locked = Locked::default();
        project.link_unreadable(&mut locked, line_feed);
        project.unreadable(&mut report, &["init", project.root_arg()], line_feed);
    }
    // An indexed file is edited and made `chmod 000`; such a link appears
    // beside indexed files.
    {
        let project = Project::indexed();
        let root = project.root_arg();
        let mut locked = Locked::default();
        project.edit(std::slice::from_ref(escape));
        locked.set(&project.root.join(escape.stored), 0o000);
        project.unreadable(&mut report, &["status", root], escape);
        project.unreadable(&mut report, &["sync", root], escape);
    }
    {
        let project = Project::of_names(&[line_feed]);
        let root = project.root_arg();
        project.run(&["init", root]);
        let mut locked = Locked::default();
        project.link_unreadable(&mut locked, line_feed);
        project.unreadable(&mut report, &["status", root], line_feed);
        project.unreadable(&mut report, &["sync", root], line_feed);
    }
    // An indexed directory that cannot be listed, then one that can be
    // listed but not searched.
    {
        let project = Project::of_names(&[]);
        let root = project.root_arg();
        let file = project.root.join(LOCKED_FILE);
        let directory = project.root.join(LOCKED_DIRECTORY.stored);
        fs::create_dir(&directory).expect("create the directory");
        fs::write(&file, "export const inner = 1;\n").expect("write the file in it");
        project.run(&["init", root]);
        let mut locked = Locked::default();
        locked.set(&directory, 0o000);
        project.unreadable(&mut report, &["status", root], &LOCKED_DIRECTORY);
        project.unreadable(&mut report, &["sync", root], &LOCKED_DIRECTORY);
        locked.set(&directory, 0o644);
        project.unreadable(&mut report, &["status", root], &LOCKED_DIRECTORY);
    }
    // An index built by the previous extraction version is upgraded from
    // source, which reads every file.
    {
        let project = Project::indexed();
        project.stage_outdated();
        let mut locked = Locked::default();
        locked.set(&project.root.join(escape.stored), 0o000);
        project.unreadable(&mut report, &["sync", project.root_arg()], escape);
    }
    report.assert_clean("errors that name an unreadable file");
}

#[test]
fn mcp_errors_name_an_unreadable_file_escaped() {
    if !permissions_bind() {
        return;
    }
    let mut report = Report::default();
    let [line_feed, escape, ..] = &NAMES;
    // An indexed file edited and made `chmod 000`, and a link to such a file
    // outside the project that appears beside indexed files. The session's
    // start-up catch-up sync records the file without its content, as `sync`
    // does, and logs no failure; the files tree then lists it.
    for (name, link) in [(escape, false), (line_feed, true)] {
        let project = if link {
            Project::of_names(&[name])
        } else {
            Project::indexed()
        };
        let mut locked = Locked::default();
        if link {
            project.run(&["init", project.root_arg()]);
            project.link_unreadable(&mut locked, name);
        } else {
            project.edit(std::slice::from_ref(name));
            locked.set(&project.root.join(name.stored), 0o000);
        }
        let mut session = Session::start(&project);
        let what = format!("session stderr, {} unreadable", name.escaped);
        match session.stderr_holding("caught up 1 file(s)") {
            Some(stderr) => report.stderr(&what, &stderr, &[]),
            None => {
                let problem = "no finished catch-up sync logged".to_string();
                report.add(&what, &[problem], &session.stderr_tail());
            }
        }
        let answer = session.answer("codegraph_status", json!({}));
        report.text(
            &format!("codegraph_status, {} unreadable", name.escaped),
            &answer,
            &[],
        );
        let answer = session.answer("codegraph_files", json!({}));
        report.text(
            &format!("codegraph_files, {} unreadable", name.escaped),
            &answer,
            &[name],
        );
    }
    // An indexed directory that cannot be listed still fails the status and
    // the catch-up sync, and their errors name it escaped.
    {
        let project = Project::of_names(&[]);
        let directory = project.root.join(LOCKED_DIRECTORY.stored);
        fs::create_dir(&directory).expect("create the directory");
        fs::write(project.root.join(LOCKED_FILE), "export const inner = 1;\n")
            .expect("write the file in it");
        project.run(&["init", project.root_arg()]);
        let mut locked = Locked::default();
        locked.set(&directory, 0o000);
        let mut session = Session::start(&project);
        let answer = session.answer("codegraph_status", json!({}));
        report.text(
            &format!("codegraph_status, {} unlistable", LOCKED_DIRECTORY.escaped),
            &answer,
            &[&LOCKED_DIRECTORY],
        );
        let what = format!("session stderr, {} unlistable", LOCKED_DIRECTORY.escaped);
        match session.stderr_holding("catch-up sync failed") {
            Some(stderr) => {
                report.stderr(&what, &stderr, &[&LOCKED_DIRECTORY]);
                if stderr.contains(LOCKED_DIRECTORY.file_name()) {
                    let problem = format!("raw name {:?}", LOCKED_DIRECTORY.file_name());
                    report.add(&what, &[problem], &stderr);
                }
            }
            None => {
                let problem = "no failed catch-up sync logged".to_string();
                report.add(&what, &[problem], &session.stderr_tail());
            }
        }
    }
    report.assert_clean("MCP answers about an unreadable file or directory");
}
