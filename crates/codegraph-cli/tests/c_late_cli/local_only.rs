//! `codegraph init --local-only` keeps a project's index folder out of git,
//! including one that already exists, and `codegraph serve` accepts
//! `--no-telemetry` (upstream `local-only-gitignore.test.ts` and
//! `serve-no-telemetry.test.ts`):
//!
//! - a new project, an index folder without a `.gitignore` (every one built
//!   before CodeGraph wrote it), one holding upstream's shareable default, and
//!   one holding only its config all end with a `.gitignore` of a lone `*`,
//!   so `git status` shows nothing of CodeGraph's; an initialized project is
//!   converted without being indexed again;
//! - a file with the user's own rules, a default the repository committed,
//!   and a `.gitignore` that is a link are left as they are, and init says
//!   why; a link's target outside the project is not touched;
//! - neither `GIT_CEILING_DIRECTORIES` nor a mount point between the index
//!   folder and the folders above it changes what git is found to say;
//! - what opens the index afterwards keeps the file, and a default checked
//!   out with Windows line endings is still recognized;
//! - several conversions of one project at once all succeed;
//! - `serve --mcp --no-telemetry` answers the session as `serve --mcp` does,
//!   `initialize` byte for byte.
//!
//! The git cases use a real repository; without git they say why and are
//! skipped. Every `codegraph` and `git` here runs with a private `HOME`, and
//! `codegraph` with registries of its own, no daemon and no watcher.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// How long a session may take to answer one request.
const ANSWER_WITHIN: Duration = Duration::from_secs(60);

/// The `.gitignore` that ignores itself too.
const LOCAL_ONLY: &str = "*\n";

/// The `.codegraph/.gitignore` upstream CodeGraph generates, meant to be
/// committed (`GITIGNORE_CONTENT`, upstream `src/directory.ts` @461a5d87).
const UPSTREAM_DEFAULT: &str = "# CodeGraph data files \u{2014} local to each machine, not for committing.\n\
# Ignore everything in .codegraph/ except this file itself, so transient\n\
# files (the database, daemon.pid, sockets, logs) never show up in git.\n\
*\n\
!.gitignore\n";

/// One upstream generated before the wildcard: its header, and no `*` line.
const UPSTREAM_STALE_DEFAULT: &str =
    "# CodeGraph data files\n*.db\n*.db-wal\n*.db-shm\ncache/\n.dirty\n";

/// Repository-locating variables (`git rev-parse --local-env-vars`). Git
/// exports them to hooks, so a test run from `pre-push` would otherwise run
/// its git commands, and the `codegraph` it starts, on the repository being
/// pushed.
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

struct Fixture {
    base: PathBuf,
    project: PathBuf,
}

impl Fixture {
    /// A project holding one source file, not indexed and not in a git
    /// repository.
    fn new() -> Self {
        Self::new_in(&std::env::temp_dir()).expect("create the fixture in the temp folder")
    }

    /// [`Fixture::new`] in the folder `parent`.
    fn new_in(parent: &Path) -> std::io::Result<Self> {
        let base = parent.join(format!(
            "cg-local-only-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join("project");
        fs::create_dir_all(base.join("home"))?;
        // From here the folder is the fixture's, which removes it on drop.
        let fixture = Self { base, project };
        fs::create_dir_all(fixture.project.join("src"))?;
        fs::write(
            fixture.project.join("src").join("a.ts"),
            "export function greet() { return 1; }\n",
        )?;
        Ok(fixture)
    }

    /// [`Fixture::new`] in `/dev/shm`, a file system mounted on another one
    /// (`/dev`'s); `None`, saying why, where there is no such folder, it is
    /// not a mount of its own, or the test may not write in it.
    #[cfg(unix)]
    fn below_a_mount_point(test: &str) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let mounted = Path::new("/dev/shm");
        let devices =
            fs::metadata(mounted).and_then(|own| Ok((own.dev(), fs::metadata("/dev")?.dev())));
        match devices {
            Ok((own, above)) if own != above => {}
            Ok(_) => {
                eprintln!("[{test}] skipped: /dev/shm is on the same file system as /dev");
                return None;
            }
            Err(error) => {
                eprintln!("[{test}] skipped: no /dev/shm here ({error})");
                return None;
            }
        }
        match Self::new_in(mounted) {
            Ok(fixture) => Some(fixture),
            Err(error) => {
                eprintln!("[{test}] skipped: cannot write in /dev/shm ({error})");
                None
            }
        }
    }

    /// [`Fixture::new`] in a git repository whose one commit holds the source
    /// file; `None`, saying why, when git does not run here.
    fn repository(test: &str) -> Option<Self> {
        if !git_runs(test) {
            return None;
        }
        let fixture = Self::new();
        fixture.git(&["init", "-q"]);
        fixture.git(&["add", "src/a.ts"]);
        fixture.git(&["commit", "-q", "-m", "baseline"]);
        Some(fixture)
    }

    /// [`Fixture::repository`], indexed by a plain `codegraph init`.
    fn indexed_repository(test: &str) -> Option<Self> {
        let fixture = Self::repository(test)?;
        let init = fixture.init(&[]);
        assert_exit(&init, 0);
        Some(fixture)
    }

    fn project_arg(&self) -> &str {
        self.project.to_str().expect("a UTF-8 temp path")
    }

    fn index_root(&self) -> PathBuf {
        self.project.join(".codegraph")
    }

    fn gitignore(&self) -> PathBuf {
        self.index_root().join(".gitignore")
    }

    fn database(&self) -> PathBuf {
        self.index_root().join("codegraph.db")
    }

    /// A folder beside the project, outside it.
    fn outside(&self) -> PathBuf {
        let outside = self.base.join("outside");
        fs::create_dir_all(&outside).unwrap();
        outside
    }

    fn seed_gitignore(&self, content: &str) {
        fs::create_dir_all(self.index_root()).unwrap();
        fs::write(self.gitignore(), content).unwrap();
    }

    fn read_gitignore(&self) -> String {
        fs::read_to_string(self.gitignore()).expect("read .codegraph/.gitignore")
    }

    /// `codegraph <args>` from the folder above the project, with the private
    /// home, registries of its own, no daemon and no watcher.
    fn command(&self, args: &[&str]) -> Command {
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
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("CODEGRAPH_TELEMETRY")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA")
            // How far git looks for a repository; a case that sets one sets
            // it itself.
            .env_remove("GIT_CEILING_DIRECTORIES")
            .env_remove("GIT_DISCOVERY_ACROSS_FILESYSTEM");
        for name in GIT_LOCAL_ENV {
            command.env_remove(name);
        }
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args)
            .stdin(Stdio::null())
            .output()
            .expect("run the codegraph binary")
    }

    /// `codegraph init -y <project> <extra>`.
    fn init(&self, extra: &[&str]) -> Output {
        let mut args = vec!["init", "-y", self.project_arg()];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    /// `git <args>` in the project, which must succeed; its stdout.
    fn git(&self, args: &[&str]) -> String {
        let output = git_command(&self.base.join("home"))
            .args(args)
            .current_dir(&self.project)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn git_status(&self) -> String {
        self.git(&["status", "--porcelain"])
    }

    /// A `serve --mcp -p <project> <extra>` session.
    fn session(&self, extra: &[&str]) -> Session {
        let mut args = vec!["serve", "--mcp", "-p", self.project_arg()];
        args.extend_from_slice(extra);
        Session::start(self.command(&args))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// `git` with the private `home`, no system configuration, no repository
/// chosen from the environment and a fixed identity.
fn git_command(home: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "CodeGraph Test")
        .env("GIT_AUTHOR_EMAIL", "codegraph-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "CodeGraph Test")
        .env("GIT_COMMITTER_EMAIL", "codegraph-test@example.invalid")
        .stdin(Stdio::null());
    for name in GIT_LOCAL_ENV {
        command.env_remove(name);
    }
    command
}

/// Whether git runs on this machine; where it does not, `test` says why it
/// is skipped rather than passing without running.
fn git_runs(test: &str) -> bool {
    match Command::new("git")
        .arg("--version")
        .stdin(Stdio::null())
        .output()
    {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            eprintln!(
                "[{test}] skipped: `git --version` failed ({})",
                output.status
            );
            false
        }
        Err(error) => {
            eprintln!("[{test}] skipped: git does not run here ({error})");
            false
        }
    }
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

#[track_caller]
fn assert_exit(output: &Output, code: i32) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
}

#[track_caller]
fn assert_says(output: &Output, text: &str) {
    assert!(
        combined(output).contains(text),
        "expected {text:?} in the output: {}",
        describe(output)
    );
}

/// The database's bytes and modification time: equal before and after an
/// init that did not index again.
fn database_state(path: &Path) -> (Vec<u8>, SystemTime) {
    let bytes = fs::read(path).expect("read the database");
    let modified = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .expect("the database's modification time");
    (bytes, modified)
}

#[test]
fn a_new_project_leaves_nothing_in_git_status() {
    let Some(fixture) = Fixture::repository("a_new_project_leaves_nothing_in_git_status") else {
        return;
    };

    let init = fixture.init(&["--local-only"]);

    assert_exit(&init, 0);
    assert_says(&init, ".codegraph/.gitignore");
    assert_says(&init, "ignores itself");
    assert!(fixture.database().is_file(), "{}", describe(&init));
    assert_eq!(fixture.read_gitignore(), LOCAL_ONLY);
    assert_eq!(fixture.git_status(), "");

    // Nothing left to convert, and init says so.
    let again = fixture.init(&["--local-only"]);
    assert_exit(&again, 0);
    assert_says(&again, ".codegraph/.gitignore already ignores itself");
    assert_eq!(fixture.read_gitignore(), LOCAL_ONLY);
}

#[test]
fn an_index_folder_without_a_gitignore_is_converted_without_indexing_again() {
    let Some(fixture) = Fixture::indexed_repository(
        "an_index_folder_without_a_gitignore_is_converted_without_indexing_again",
    ) else {
        return;
    };
    // As every index folder built before CodeGraph wrote the file.
    fs::remove_file(fixture.gitignore()).unwrap();
    assert!(
        fixture.git_status().contains(".codegraph/"),
        "the index folder shows in git before the conversion"
    );
    let before = database_state(&fixture.database());

    let init = fixture.init(&["--local-only"]);

    assert_exit(&init, 0);
    assert_says(&init, "Already initialized");
    assert_says(&init, ".codegraph/.gitignore now ignores itself");
    assert_eq!(fixture.read_gitignore(), LOCAL_ONLY);
    assert!(
        database_state(&fixture.database()) == before,
        "the database was rebuilt or rewritten: {}",
        describe(&init)
    );
    assert_eq!(fixture.git_status(), "");
}

#[test]
fn an_index_folder_holding_upstreams_default_is_converted() {
    for (label, content) in [
        ("the default", UPSTREAM_DEFAULT),
        ("a default from before the wildcard", UPSTREAM_STALE_DEFAULT),
    ] {
        let Some(fixture) =
            Fixture::indexed_repository("an_index_folder_holding_upstreams_default_is_converted")
        else {
            return;
        };
        fixture.seed_gitignore(content);
        assert!(
            fixture.git_status().contains(".codegraph/"),
            "{label}: the index folder shows in git before the conversion"
        );

        let init = fixture.init(&["--local-only"]);

        assert_exit(&init, 0);
        assert_says(&init, ".codegraph/.gitignore now ignores itself");
        assert_eq!(fixture.read_gitignore(), LOCAL_ONLY, "{label}");
        assert_eq!(fixture.git_status(), "", "{label}");
    }
}

#[test]
fn a_default_the_repository_committed_is_left_and_init_says_why() {
    let Some(fixture) =
        Fixture::indexed_repository("a_default_the_repository_committed_is_left_and_init_says_why")
    else {
        return;
    };
    fixture.seed_gitignore(UPSTREAM_DEFAULT);
    fixture.git(&["add", ".codegraph/.gitignore"]);
    fixture.git(&["commit", "-q", "-m", "share the rule"]);

    let init = fixture.init(&["--local-only"]);

    assert_exit(&init, 0);
    assert_says(
        &init,
        "Left .codegraph/.gitignore as it is because it is committed",
    );
    assert_eq!(fixture.read_gitignore(), UPSTREAM_DEFAULT);
    assert_eq!(fixture.git_status(), "");
}

/// `GIT_CEILING_DIRECTORIES` naming the project keeps git, asked in the
/// index folder, out of the project, where the repository is; init asks git
/// without it, so the committed default is still found and left.
#[test]
fn a_committed_default_is_left_when_git_ceiling_directories_names_the_project() {
    let Some(fixture) = Fixture::indexed_repository(
        "a_committed_default_is_left_when_git_ceiling_directories_names_the_project",
    ) else {
        return;
    };
    fixture.seed_gitignore(UPSTREAM_DEFAULT);
    fixture.git(&["add", ".codegraph/.gitignore"]);
    fixture.git(&["commit", "-q", "-m", "share the rule"]);

    let init = fixture
        .command(&["init", "-y", fixture.project_arg(), "--local-only"])
        .env("GIT_CEILING_DIRECTORIES", &fixture.project)
        .stdin(Stdio::null())
        .output()
        .expect("run the codegraph binary");

    assert_exit(&init, 0);
    assert_says(
        &init,
        "Left .codegraph/.gitignore as it is because it is committed",
    );
    assert_eq!(fixture.read_gitignore(), UPSTREAM_DEFAULT);
    assert_eq!(fixture.git_status(), "");
}

/// Where init cannot ask git, a default is left as if git tracked it. Unix
/// only: on Windows a program is also looked up beside the executable, in
/// the system folders and on the parent's `PATH`, so an empty `PATH` does
/// not hide git.
#[cfg(unix)]
#[test]
fn a_default_init_cannot_ask_git_about_is_left_and_init_says_why() {
    let Some(fixture) = Fixture::indexed_repository(
        "a_default_init_cannot_ask_git_about_is_left_and_init_says_why",
    ) else {
        return;
    };
    fixture.seed_gitignore(UPSTREAM_DEFAULT);
    let no_git = fixture.base.join("no-git");
    fs::create_dir_all(&no_git).unwrap();

    let init = fixture
        .command(&["init", "-y", fixture.project_arg(), "--local-only"])
        .env("PATH", &no_git)
        .stdin(Stdio::null())
        .output()
        .expect("run the codegraph binary");

    assert_exit(&init, 0);
    assert_says(
        &init,
        "Left .codegraph/.gitignore as it is because git could not say whether it is committed",
    );
    assert_eq!(fixture.read_gitignore(), UPSTREAM_DEFAULT);
}

#[test]
fn a_file_with_the_users_own_rules_is_left_and_init_says_why() {
    let added_to = format!("{UPSTREAM_DEFAULT}!shared-notes.md\n");
    for (label, content) in [
        ("the user wrote", "codegraph.db\n"),
        (
            "upstream generated and the user added to",
            added_to.as_str(),
        ),
    ] {
        let Some(fixture) = Fixture::indexed_repository(
            "a_file_with_the_users_own_rules_is_left_and_init_says_why",
        ) else {
            return;
        };
        fixture.seed_gitignore(content);

        let init = fixture.init(&["--local-only"]);

        assert_exit(&init, 0);
        assert_says(
            &init,
            "Left .codegraph/.gitignore as it is because it has your own rules",
        );
        assert_eq!(fixture.read_gitignore(), content, "{label}");
    }
}

/// Make `link` a file link to `target`. Windows allows one only with
/// Developer Mode or administrator rights.
fn make_file_link(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link)
    }
}

#[test]
fn a_gitignore_that_links_out_of_the_project_is_left_with_its_target() {
    let test = "a_gitignore_that_links_out_of_the_project_is_left_with_its_target";
    let Some(fixture) = Fixture::indexed_repository(test) else {
        return;
    };
    // The target holds the default, which a conversion would rewrite.
    let target = fixture.outside().join("gitignore");
    fs::write(&target, UPSTREAM_DEFAULT).unwrap();
    fs::remove_file(fixture.gitignore()).unwrap();
    if let Err(error) = make_file_link(&target, &fixture.gitignore()) {
        eprintln!("[{test}] skipped: this machine can't create a file link ({error})");
        return;
    }

    let init = fixture.init(&["--local-only"]);

    assert_exit(&init, 0);
    assert_says(&init, "Left .codegraph/.gitignore as it is");
    let entry = fs::symlink_metadata(fixture.gitignore()).unwrap();
    assert!(entry.file_type().is_symlink(), "{}", describe(&init));
    assert_eq!(fs::read_link(fixture.gitignore()).unwrap(), target);
    assert_eq!(fs::read_to_string(&target).unwrap(), UPSTREAM_DEFAULT);
}

/// A junction where the file belongs is left as it is, and so is the folder
/// it leads to.
#[cfg(windows)]
#[test]
fn a_gitignore_that_is_a_junction_out_of_the_project_is_left() {
    let Some(fixture) =
        Fixture::indexed_repository("a_gitignore_that_is_a_junction_out_of_the_project_is_left")
    else {
        return;
    };
    let target = fixture.outside().join("folder");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("sentinel"), "sentinel").unwrap();
    fs::remove_file(fixture.gitignore()).unwrap();
    // `mklink` reads a `/` in its arguments as the start of a switch, and
    // both paths are joined a component at a time, so neither holds one.
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(fixture.gitignore())
        .arg(&target)
        .output()
        .expect("run mklink");
    assert!(made.status.success(), "mklink /J: {made:?}");

    let init = fixture.init(&["--local-only"]);

    assert_exit(&init, 0);
    assert_says(&init, "Left .codegraph/.gitignore as it is");
    // Still the junction: `std` reports one as a link, not a file.
    assert!(
        fs::symlink_metadata(fixture.gitignore())
            .unwrap()
            .file_type()
            .is_symlink(),
        "{}",
        describe(&init)
    );
    let names: Vec<_> = fs::read_dir(&target)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["sentinel"]);
    assert_eq!(
        fs::read_to_string(target.join("sentinel")).unwrap(),
        "sentinel"
    );
    // The junction goes first: removing the project through it would empty
    // the folder it leads to.
    fs::remove_dir(fixture.gitignore()).unwrap();
}

#[test]
fn what_opens_the_index_afterwards_keeps_the_file() {
    let Some(fixture) = Fixture::repository("what_opens_the_index_afterwards_keeps_the_file")
    else {
        return;
    };
    assert_exit(&fixture.init(&["--local-only"]), 0);

    let project = fixture.project_arg();
    for args in [
        &["sync", project][..],
        &["status", project][..],
        &["index", project, "--quiet"][..],
        &["init", "-y", project][..],
    ] {
        let output = fixture.run(args);
        assert_exit(&output, 0);
        assert_eq!(fixture.read_gitignore(), LOCAL_ONLY, "after {args:?}");
    }
    assert_eq!(fixture.git_status(), "");
}

#[test]
fn windows_line_endings_are_recognized() {
    let Some(fixture) = Fixture::indexed_repository("windows_line_endings_are_recognized") else {
        return;
    };

    // A default checked out with CRLF line endings is still the default.
    fixture.seed_gitignore(&UPSTREAM_DEFAULT.replace('\n', "\r\n"));
    let init = fixture.init(&["--local-only"]);
    assert_exit(&init, 0);
    assert_says(&init, ".codegraph/.gitignore now ignores itself");
    assert_eq!(fixture.read_gitignore(), LOCAL_ONLY);

    // A lone `*` with a CRLF line ending already ignores itself.
    fixture.seed_gitignore("*\r\n");
    let init = fixture.init(&["--local-only"]);
    assert_exit(&init, 0);
    assert_says(&init, ".codegraph/.gitignore already ignores itself");
    assert_eq!(fixture.read_gitignore(), "*\r\n");
}

#[test]
fn an_index_folder_holding_only_its_config_gets_the_file_when_first_built() {
    let Some(fixture) = Fixture::repository(
        "an_index_folder_holding_only_its_config_gets_the_file_when_first_built",
    ) else {
        return;
    };
    // The local config AGENTS.md suggests, written before the first init.
    fs::create_dir_all(fixture.index_root()).unwrap();
    fs::write(
        fixture.index_root().join("config.toml"),
        "[app]\nname = \"local-only\"\n",
    )
    .unwrap();

    let init = fixture.init(&["--local-only"]);

    assert_exit(&init, 0);
    assert!(fixture.database().is_file(), "{}", describe(&init));
    assert_says(&init, ".codegraph/.gitignore now ignores itself");
    assert_eq!(fixture.read_gitignore(), LOCAL_ONLY);
    assert_eq!(fixture.git_status(), "");
}

#[test]
fn outside_a_git_repository_upstreams_default_is_converted() {
    if !git_runs("outside_a_git_repository_upstreams_default_is_converted") {
        return;
    }
    let fixture = Fixture::new();
    assert_exit(&fixture.init(&[]), 0);
    fixture.seed_gitignore(UPSTREAM_DEFAULT);

    let init = fixture.init(&["--local-only"]);

    assert_exit(&init, 0);
    assert_says(&init, ".codegraph/.gitignore now ignores itself");
    assert_eq!(fixture.read_gitignore(), LOCAL_ONLY);
}

/// Outside a git repository on a file system mounted on another, git that
/// stops looking at the mount point has not looked above it; init asks git
/// to look across file systems, so the default is converted as it is
/// anywhere else outside a repository. Unix only, and only where
/// `/dev/shm` is a mount of its own.
#[cfg(unix)]
#[test]
fn outside_a_git_repository_below_a_mount_point_upstreams_default_is_converted() {
    let test = "outside_a_git_repository_below_a_mount_point_upstreams_default_is_converted";
    if !git_runs(test) {
        return;
    }
    let Some(fixture) = Fixture::below_a_mount_point(test) else {
        return;
    };
    assert_exit(&fixture.init(&[]), 0);
    fixture.seed_gitignore(UPSTREAM_DEFAULT);

    let init = fixture.init(&["--local-only"]);

    assert_exit(&init, 0);
    assert_says(&init, ".codegraph/.gitignore now ignores itself");
    assert_eq!(fixture.read_gitignore(), LOCAL_ONLY);
}

/// Several `init --local-only` runs on one project at once each convert the
/// default or find it converted, and none fails: each stages the new file
/// under a name of its own, so none removes the file another is about to
/// rename. Unix only: the test pins the staging names, and how Windows
/// replaces a file other processes are reading at the same moment is not
/// what it measures.
#[cfg(unix)]
#[test]
fn concurrent_conversions_of_one_project_all_succeed() {
    const RUNS: usize = 4;
    const ROUNDS: usize = 12;
    const ROUND_WITHIN: Duration = Duration::from_secs(120);
    let Some(fixture) =
        Fixture::indexed_repository("concurrent_conversions_of_one_project_all_succeed")
    else {
        return;
    };
    let logs = fixture.base.join("concurrent");
    fs::create_dir_all(&logs).unwrap();

    for round in 0..ROUNDS {
        fixture.seed_gitignore(UPSTREAM_DEFAULT);
        let mut runs: Vec<(PathBuf, Child)> = (0..RUNS)
            .map(|run| {
                let log = logs.join(format!("{round}-{run}.log"));
                let out = fs::File::create(&log).unwrap();
                let err = out.try_clone().unwrap();
                let child = fixture
                    .command(&["init", "-y", fixture.project_arg(), "--local-only"])
                    .stdin(Stdio::null())
                    .stdout(out)
                    .stderr(err)
                    .spawn()
                    .expect("start the codegraph binary");
                (log, child)
            })
            .collect();
        let deadline = Instant::now() + ROUND_WITHIN;
        let mut ended = vec![None; RUNS];
        while ended.iter().any(Option::is_none) {
            for ((_, child), status) in runs.iter_mut().zip(ended.iter_mut()) {
                if status.is_none() {
                    *status = child.try_wait().expect("poll an init");
                }
            }
            if ended.iter().all(Option::is_some) {
                break;
            }
            if Instant::now() >= deadline {
                for (_, child) in &mut runs {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                panic!("round {round}: an init did not finish within {ROUND_WITHIN:?}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        for ((log, _), status) in runs.iter().zip(&ended) {
            let status = status.expect("every init ended");
            assert!(
                status.success(),
                "round {round}: {status}: {}",
                fs::read_to_string(log).unwrap_or_default()
            );
        }
        assert_eq!(fixture.read_gitignore(), LOCAL_ONLY, "round {round}");
    }

    let staged: Vec<_> = fs::read_dir(fixture.index_root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".gitignore") && name != ".gitignore")
        .collect();
    assert!(staged.is_empty(), "staging files left: {staged:?}");
    assert_eq!(fixture.git_status(), "");
}

#[test]
fn the_index_folder_codegraph_dir_names_is_the_one_converted() {
    let Some(fixture) =
        Fixture::repository("the_index_folder_codegraph_dir_names_is_the_one_converted")
    else {
        return;
    };
    let custom = fixture.project.join(".cg-custom");
    let init = |extra: &[&str]| {
        let mut args = vec!["init", "-y", fixture.project_arg()];
        args.extend_from_slice(extra);
        fixture
            .command(&args)
            .env("CODEGRAPH_DIR", ".cg-custom")
            .stdin(Stdio::null())
            .output()
            .expect("run the codegraph binary")
    };
    assert_exit(&init(&[]), 0);
    fs::remove_file(custom.join(".gitignore")).unwrap();

    let converted = init(&["--local-only"]);

    assert_exit(&converted, 0);
    assert_says(&converted, ".cg-custom/.gitignore now ignores itself");
    assert_eq!(
        fs::read_to_string(custom.join(".gitignore")).unwrap(),
        LOCAL_ONLY
    );
    assert!(!fixture.index_root().exists(), "{}", describe(&converted));
    assert_eq!(fixture.git_status(), "");
}

#[test]
fn init_help_offers_local_only() {
    let fixture = Fixture::new();
    let help = fixture.run(&["init", "--help"]);
    assert_exit(&help, 0);
    assert_says(&help, "--local-only");
}

/// One `serve --mcp` session over stdio.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Option<thread::JoinHandle<String>>,
}

impl Session {
    fn start(mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn serve --mcp");
        let stdout = child.stdout.take().expect("serve stdout");
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut stderr_pipe = child.stderr.take().expect("serve stderr");
        let stderr = thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut stderr_pipe, &mut text);
            text
        });
        let stdin = child.stdin.take();
        Self {
            child,
            stdin,
            lines,
            stderr: Some(stderr),
        }
    }

    fn send(&mut self, frame: &Value) {
        if let Some(stdin) = self.stdin.as_mut() {
            // A server that refused its arguments has gone already; what it
            // said is reported when no answer comes.
            let _ = writeln!(stdin, "{frame}").and_then(|()| stdin.flush());
        }
    }

    /// The line answering request `id`, as the server wrote it, or what the
    /// session printed when it did not answer.
    fn answer(&mut self, id: u64) -> Result<String, String> {
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(line) = self.lines.recv_timeout(left) else {
                return Err(self.finish());
            };
            let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if value["id"] == json!(id) {
                return Ok(line);
            }
        }
    }

    /// Close stdin, wait for the process, and say how it ended.
    fn finish(&mut self) -> String {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break status.to_string(),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break "killed after 30 s".to_string();
                }
            }
        };
        let stderr = self
            .stderr
            .take()
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default();
        format!("{status}; stderr: {}", stderr.trim())
    }

    /// The answers to `initialize` and `tools/list`, as the server wrote
    /// them.
    fn initialize_and_list_tools(mut self) -> (String, String) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "local-only", "version": "0"}
            }
        }));
        let initialize = self
            .answer(1)
            .unwrap_or_else(|ended| panic!("no answer to initialize: {ended}"));
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        self.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}));
        let tools = self
            .answer(2)
            .unwrap_or_else(|ended| panic!("no answer to tools/list: {ended}"));
        self.finish();
        (initialize, tools)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.stderr.is_some() {
            self.finish();
        }
    }
}

#[test]
fn serve_accepts_no_telemetry_and_answers_as_it_does_without() {
    let fixture = Fixture::new();
    assert_exit(&fixture.init(&[]), 0);

    let (initialize, tools) = fixture
        .session(&["--no-telemetry"])
        .initialize_and_list_tools();
    let (plain_initialize, plain_tools) = fixture.session(&[]).initialize_and_list_tools();

    let initialized: Value = serde_json::from_str(&initialize).unwrap();
    assert_eq!(
        initialized["result"]["serverInfo"]["name"], "codegraph",
        "{initialize}"
    );
    let listed: Value = serde_json::from_str(&tools).unwrap();
    assert!(
        listed["result"]["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty()),
        "{tools}"
    );
    assert_eq!(initialize, plain_initialize);
    assert_eq!(tools, plain_tools);
}

#[test]
fn serve_help_offers_no_telemetry() {
    let fixture = Fixture::new();
    let help = fixture.run(&["serve", "--help"]);
    assert_exit(&help, 0);
    assert_says(&help, "--no-telemetry");
}
