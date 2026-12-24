//! On Windows, a path that starts with two separators and names no share
//! (`\\server\`, `\\server`, `//server//share/proj`). Rust's `Path` finds no
//! prefix in such a path, so made absolute it would read as a folder on the
//! current drive (`C:\server`), while Win32 opens it on the server it names.
//!
//! - Every command that takes a project path refuses such a spelling as a
//!   network path, with the words an MCP tool call gets for one, and exits 1
//!   before it reads or changes anything, even when the folder on the current
//!   drive holds an index: nothing on stdout, `--json` included, and the
//!   folder's entries, lengths and modification times are unchanged.
//! - The prompt hook stays silent for such a `cwd` or `--path` and ends well.
//! - A device path (`\\?\C:\x`, `\\.\C:\x`), a drive path and a path rooted on
//!   the current drive (`\x`) are read as before.
//!
//! The folder each spelling would read as, `<drive>:\<name>`, is made on the
//! drive of the temporary directory the commands run in, and indexed. Every
//! `codegraph` here runs with a private `HOME`, registries of its own, no
//! daemon, no watcher, no browser and none of the switches a developer's
//! shell may set.

use std::fmt;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// How long one command may run. A refused command ends at once; one that
/// serves the folder instead (a server, the viewer) is stopped here.
const RUN_WITHIN: Duration = Duration::from_secs(60);

/// What a refused spelling gets, followed by the spelling as given.
const NETWORK_REFUSAL: &str = "Refusing to operate on a network or device path: ";

/// A prompt that clears the hook's gate on its own (`how`, `does`) and names
/// a symbol of the fixture.
const PROMPT: &str = "how does Counter work";

/// A temporary directory to run the commands in, and an indexed folder
/// `<drive>:\<name>` at the root of the same drive.
struct Fixture {
    /// The commands' current directory, private home and registries.
    base: PathBuf,
    /// The drive of `base`, such as `C:`.
    drive: String,
    /// The folder's name, the server name of each spelling.
    name: String,
    runs: AtomicU32,
}

impl Fixture {
    fn new() -> Self {
        let n = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pid = std::process::id();
        let base = std::env::temp_dir().join(format!("cg-unc-spellings-{pid}-{n}-{stamp}"));
        fs::create_dir_all(base.join("home")).unwrap();
        let fixture = Self {
            drive: drive_of(&base),
            base,
            name: format!("cg-unc-{pid}-{n}-{stamp}"),
            runs: AtomicU32::new(0),
        };
        let folder = fixture.folder();
        assert!(!folder.exists(), "{} exists already", folder.display());
        copy_tree(&mini_fixture(), &folder);
        fs::create_dir_all(folder.join("share").join("proj")).unwrap();
        let folder_arg = fixture.drive_path();
        let init = fixture.run(&["init", folder_arg.as_str()], None, &[]);
        assert!(init.ended_well(), "{init}");
        fixture
    }

    /// `<drive>:\<name>`.
    fn folder(&self) -> PathBuf {
        PathBuf::from(self.drive_path())
    }

    fn drive_path(&self) -> String {
        format!(r"{}\{}", self.drive, self.name)
    }

    /// `\\<name>\`
    fn share_root(&self) -> String {
        format!(r"\\{}\", self.name)
    }

    /// `\\<name>`
    fn bare(&self) -> String {
        format!(r"\\{}", self.name)
    }

    /// `//<name>/`
    fn forward_root(&self) -> String {
        format!("//{}/", self.name)
    }

    /// `//<name>//share/proj`
    fn forward(&self) -> String {
        format!("//{}//share/proj", self.name)
    }

    /// `\\<name>\\share\proj`
    fn doubled(&self) -> String {
        format!(r"\\{}\\share\proj", self.name)
    }

    /// `\\`: two separators and nothing else. Made absolute it would read
    /// as the current drive's root, which `index` and `sync` refuse in other
    /// words.
    fn separators(&self) -> String {
        r"\\".to_string()
    }

    /// `codegraph <args>` in `base`, with `stdin` as its input (none when
    /// `None`), the private home, registries of its own, no daemon, no
    /// watcher, no browser and `env` on top. Stopped after [`RUN_WITHIN`].
    fn run(&self, args: &[&str], stdin: Option<&str>, env: &[(&str, &str)]) -> Ran {
        let n = self.runs.fetch_add(1, Ordering::Relaxed);
        let stdout = self.base.join(format!("run-{n}.stdout"));
        let stderr = self.base.join(format!("run-{n}.stderr"));
        let input = match stdin {
            Some(text) => {
                let file = self.base.join(format!("run-{n}.stdin"));
                fs::write(&file, text).unwrap();
                Stdio::from(File::open(&file).unwrap())
            }
            None => Stdio::null(),
        };
        let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
        command
            .args(args)
            .current_dir(&self.base)
            .env("HOME", self.base.join("home"))
            .env("USERPROFILE", self.base.join("home"))
            .env("XDG_CONFIG_HOME", self.base.join("xdg"))
            .env("HERMES_HOME", self.base.join("hermes"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env("CODEGRAPH_BROWSER", "none")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("CODEGRAPH_UI")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA")
            .stdin(input)
            .stdout(File::create(&stdout).unwrap())
            .stderr(File::create(&stderr).unwrap());
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("run the codegraph binary");
        let deadline = Instant::now() + RUN_WITHIN;
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait for codegraph") {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        Ran {
            args: args.join(" "),
            status,
            stdout: read_lossy(&stdout),
            stderr: read_lossy(&stderr),
        }
    }

    /// `codegraph <args>` must be refused for `spelling`: exit 1, the
    /// network-path refusal of `spelling` on stderr, nothing on stdout, and
    /// the folder exactly as it was before the command. What is wrong, or
    /// `None`.
    fn refused(&self, args: &[&str], spelling: &str, env: &[(&str, &str)]) -> Option<String> {
        let before = snapshot(&self.folder());
        let ran = self.run(args, None, env);
        let after = snapshot(&self.folder());
        let mut wrong = Vec::new();
        if ran.status.and_then(|status| status.code()) != Some(1) {
            wrong.push("did not exit 1");
        }
        if !ran.stderr.contains(&format!("{NETWORK_REFUSAL}{spelling}")) {
            wrong.push("no network-path refusal of the spelling on stderr");
        }
        if !ran.stdout.trim().is_empty() {
            wrong.push("wrote to stdout");
        }
        if before != after {
            wrong.push("changed the folder");
        }
        (!wrong.is_empty()).then(|| format!("{}: {ran}", wrong.join(", ")))
    }

    /// The prompt hook must say nothing and end well for `stdin` and `args`.
    fn hook_silent(&self, args: &[&str], stdin: Option<&str>) -> Option<String> {
        let ran = self.run(args, stdin, &[]);
        (!ran.ended_well() || !ran.stdout.trim().is_empty())
            .then(|| format!("prompt hook not silent: {ran}; stdin {stdin:?}"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for dir in [self.folder(), self.base.clone()] {
            // A process just stopped can hold a file for a moment longer.
            for _ in 0..20 {
                if fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// One of the fixture's spellings.
type Spelling = fn(&Fixture) -> String;

/// One `codegraph` run.
struct Ran {
    args: String,
    /// `None` when it was still running after [`RUN_WITHIN`] and was stopped.
    status: Option<ExitStatus>,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn ended_well(&self) -> bool {
        self.status.is_some_and(|status| status.success())
    }
}

impl fmt::Display for Ran {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status = match self.status {
            Some(status) => status.to_string(),
            None => format!("still running after {RUN_WITHIN:?}, stopped"),
        };
        write!(
            f,
            "codegraph {}: {status}\nstdout: {}\nstderr: {}",
            self.args,
            self.stdout.trim(),
            self.stderr.trim()
        )
    }
}

/// The drive `path` is on, such as `C:`.
fn drive_of(path: &Path) -> String {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                format!("{}:", char::from(letter))
            }
            other => panic!("{} is not on a drive letter: {other:?}", path.display()),
        },
        _ => panic!("{} has no drive", path.display()),
    }
}

/// Every entry under `root`, `root` included, with its kind, length and
/// modification time, in path order.
fn snapshot(root: &Path) -> Vec<String> {
    fn walk(root: &Path, path: &Path, entries: &mut Vec<String>) {
        let relative = path.strip_prefix(root).unwrap_or(path).display();
        let Ok(metadata) = fs::symlink_metadata(path) else {
            entries.push(format!("{relative}: unreadable"));
            return;
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|since| since.as_nanos());
        let kind = if metadata.is_dir() { "dir" } else { "file" };
        entries.push(format!(
            "{relative}: {kind} {} {modified:?}",
            metadata.len()
        ));
        if metadata.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                walk(root, &entry.unwrap().path(), entries);
            }
        }
    }
    let mut entries = Vec::new();
    walk(root, root, &mut entries);
    entries.sort();
    entries
}

fn read_lossy(path: &Path) -> String {
    String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).into_owned()
}

fn mini_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("codegraph-cli is under crates/")
        .join("codegraph-bench/fixtures/mini")
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&source, &target);
        } else {
            fs::copy(&source, &target).unwrap();
        }
    }
}

#[track_caller]
fn assert_none_wrong(what: &str, problems: Vec<String>) {
    assert!(problems.is_empty(), "{what}:\n\n{}", problems.join("\n\n"));
}

#[test]
fn lifecycle_commands_refuse_a_spelling_that_names_no_share() {
    let cases: [(&str, Spelling); 7] = [
        ("init", Fixture::share_root),
        ("index", Fixture::bare),
        ("index", Fixture::separators),
        ("sync", Fixture::forward_root),
        ("sync", Fixture::separators),
        ("uninit --force", Fixture::share_root),
        ("unlock", Fixture::doubled),
    ];
    let mut problems = Vec::new();
    for (command, spelling) in cases {
        let fixture = Fixture::new();
        let spelling = spelling(&fixture);
        let mut args: Vec<&str> = command.split(' ').collect();
        args.push(spelling.as_str());
        problems.extend(fixture.refused(&args, &spelling, &[]));
    }
    assert_none_wrong(
        "a lifecycle command took a spelling that names no share",
        problems,
    );
}

#[test]
fn status_and_read_commands_refuse_a_spelling_that_names_no_share() {
    let fixture = Fixture::new();
    let (root, bare, forward, doubled) = (
        fixture.share_root(),
        fixture.bare(),
        fixture.forward(),
        fixture.doubled(),
    );
    let (root, bare, forward, doubled) = (
        root.as_str(),
        bare.as_str(),
        forward.as_str(),
        doubled.as_str(),
    );
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["status", root], root),
        (vec!["status", "--json", forward], forward),
        (vec!["search", "add", "-p", forward], forward),
        (vec!["search", "add", "--json", "-p", root], root),
        (vec!["files", "-p", root], root),
        (vec!["explore", "Counter", "-p", bare], bare),
        (vec!["node", "Counter", "-p", doubled], doubled),
        (vec!["callers", "add", "-p", root], root),
        (vec!["callees", "increment", "-p", root], root),
        (vec!["impact", "add", "-p", root], root),
        (vec!["affected", "src/math.ts", "-p", root], root),
        (vec!["check", "-p", root], root),
        (vec!["audit", "--orphans", "-p", root], root),
        (vec!["export", "-p", root], root),
        (vec!["context", "Counter", "-p", root], root),
    ];
    let problems = cases
        .iter()
        .filter_map(|(args, spelling)| fixture.refused(args, spelling, &[]))
        .collect();
    assert_none_wrong(
        "status or a read command took a spelling that names no share",
        problems,
    );
}

#[test]
fn servers_and_the_viewer_refuse_a_spelling_that_names_no_share() {
    let mut problems = Vec::new();

    let fixture = Fixture::new();
    let root = fixture.share_root();
    let root = root.as_str();
    problems.extend(fixture.refused(&["serve", "--mcp", "--path", root], root, &[]));
    drop(fixture);

    let fixture = Fixture::new();
    let forward = fixture.forward();
    let forward = forward.as_str();
    problems.extend(fixture.refused(
        &[
            "serve",
            "--http",
            "--http-addr",
            "127.0.0.1:0",
            "--path",
            forward,
        ],
        forward,
        &[],
    ));
    drop(fixture);

    let fixture = Fixture::new();
    let root = fixture.share_root();
    let root = root.as_str();
    problems.extend(fixture.refused(
        &["ui", root, "--no-open", "--port", "0"],
        root,
        &[("CODEGRAPH_UI", "1")],
    ));
    drop(fixture);

    assert_none_wrong(
        "a server or the viewer took a spelling that names no share",
        problems,
    );
}

#[test]
fn the_prompt_hook_stays_silent_for_a_spelling_that_names_no_share() {
    let fixture = Fixture::new();
    let payload = |cwd: &str| json!({ "prompt": PROMPT, "cwd": cwd }).to_string();
    let mut problems = Vec::new();

    // The folder itself answers, so silence below comes from the spelling.
    let answered = fixture.run(&["prompt-hook"], Some(&payload(&fixture.drive_path())), &[]);
    if !answered.ended_well() || !answered.stdout.contains("<codegraph_context") {
        problems.push(format!("the folder itself got no context: {answered}"));
    }

    for cwd in [fixture.share_root(), fixture.forward()] {
        problems.extend(fixture.hook_silent(&["prompt-hook"], Some(&payload(&cwd))));
    }
    let root = fixture.share_root();
    problems.extend(fixture.hook_silent(
        &[
            "prompt-hook",
            "--path",
            root.as_str(),
            "--query",
            "Counter()",
        ],
        None,
    ));
    assert_none_wrong(
        "the prompt hook read a spelling that names no share",
        problems,
    );
}

#[test]
fn device_drive_and_rooted_spellings_are_read_as_before() {
    let fixture = Fixture::new();
    let spellings = [
        format!(r"\\?\{}", fixture.drive_path()),
        format!(r"\\.\{}", fixture.drive_path()),
        fixture.drive_path(),
        format!(r"\{}", fixture.name),
    ];
    let mut problems = Vec::new();
    for spelling in &spellings {
        let spelling = spelling.as_str();
        let status = fixture.run(&["status", "--json", spelling], None, &[]);
        let initialized = serde_json::from_str::<Value>(&status.stdout)
            .ok()
            .and_then(|value| value.get("initialized").and_then(Value::as_bool));
        if !status.ended_well() || initialized != Some(true) {
            problems.push(format!("status of {spelling}: {status}"));
        }
        let search = fixture.run(&["search", "add", "-p", spelling], None, &[]);
        if !search.ended_well() || !search.stdout.contains("src/math.ts") {
            problems.push(format!("search in {spelling}: {search}"));
        }
        for ran in [&status, &search] {
            if ran.stderr.contains(NETWORK_REFUSAL) {
                problems.push(format!("{spelling} refused as a network path: {ran}"));
            }
        }
    }
    assert_none_wrong(
        "a device, drive or rooted spelling was not read as before",
        problems,
    );
}
