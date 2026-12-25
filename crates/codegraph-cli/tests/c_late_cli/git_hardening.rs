//! The `codegraph` binary never runs a program the repository being indexed
//! configures for git: in a repository whose `core.fsmonitor` names a hook
//! that writes a marker file, `init`, `status` and `init --local-only` (which
//! asks git whether it tracks the index folder's `.gitignore`) all leave the
//! marker unwritten, while plain git writes it. The same holds for a clean
//! filter that a `.gitattributes` git still reads from its index marks, also
//! when the caller's environment sets `GIT_LITERAL_PATHSPECS`, and for one
//! git would be asked about in another folder because a folder's name breaks
//! the lines `git rev-parse` prints.
//!
//! Every `codegraph` and `git` here runs with a private `HOME`, no system or
//! global git configuration, and `codegraph` with registries of its own, no
//! daemon and no watcher.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// Repository-locating variables (`git rev-parse --local-env-vars`): a test
/// run from `pre-push` must not run its git, or the `codegraph` it starts, on
/// the repository being pushed.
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

/// The `.codegraph/.gitignore` upstream CodeGraph generates, which `init
/// --local-only` converts once git says it does not track it.
const UPSTREAM_DEFAULT: &str = "# CodeGraph data files \u{2014} local to each machine, not for committing.\n\
# Ignore everything in .codegraph/ except this file itself, so transient\n\
# files (the database, daemon.pid, sockets, logs) never show up in git.\n\
*\n\
!.gitignore\n";

struct Fixture {
    base: PathBuf,
    project: PathBuf,
    marker: PathBuf,
}

impl Fixture {
    /// A git repository whose one commit holds a source file.
    fn new() -> Self {
        Self::with_work_tree("project")
    }

    /// [`Fixture::new`] with its work tree in a folder named `name`.
    fn with_work_tree(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-git-hardening-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join(name);
        fs::create_dir_all(project.join("src")).unwrap();
        fs::create_dir_all(base.join("home")).unwrap();
        fs::write(base.join("gitconfig"), "").unwrap();
        let fixture = Self {
            marker: base.join("marker"),
            base,
            project,
        };
        fs::write(
            fixture.project.join("src").join("a.ts"),
            "export function greet() { return 1; }\n",
        )
        .unwrap();
        fixture.git(&["init", "-q"]);
        fixture.git(&["add", "src/a.ts"]);
        fixture.git(&["commit", "-q", "-m", "baseline"]);
        fixture
    }

    fn project_arg(&self) -> &str {
        self.project.to_str().expect("a UTF-8 temp path")
    }

    /// The private environment every `git` and `codegraph` here shares.
    fn isolate(&self, command: &mut Command) {
        let home = self.base.join("home");
        command
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", self.base.join("xdg"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.base.join("gitconfig"))
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env_remove("GIT_CEILING_DIRECTORIES")
            .env_remove("GIT_DISCOVERY_ACROSS_FILESYSTEM")
            .stdin(Stdio::null());
        for name in GIT_LOCAL_ENV {
            command.env_remove(name);
        }
    }

    /// Plain git in the project, as the test's author.
    fn plain_git(&self) -> Command {
        let mut command = Command::new("git");
        self.isolate(&mut command);
        command
            .current_dir(&self.project)
            .env("GIT_AUTHOR_NAME", "CodeGraph Test")
            .env("GIT_AUTHOR_EMAIL", "codegraph-test@example.invalid")
            .env("GIT_COMMITTER_NAME", "CodeGraph Test")
            .env("GIT_COMMITTER_EMAIL", "codegraph-test@example.invalid");
        command
    }

    /// `git <args>` in the project, which must succeed.
    fn git(&self, args: &[&str]) {
        let output = self.plain_git().args(args).output().expect("run git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// `codegraph <args>` from the folder above the project, with registries
    /// of its own, no daemon and no watcher.
    fn codegraph(&self, args: &[&str]) -> Output {
        self.codegraph_with(args, &[])
    }

    /// [`Self::codegraph`] with `env` added to its environment.
    fn codegraph_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
        self.isolate(&mut command);
        command
            .args(args)
            .envs(env.iter().copied())
            .current_dir(&self.base)
            .env("HERMES_HOME", self.base.join("hermes"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("CODEGRAPH_TELEMETRY")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA");
        command.output().expect("run the codegraph binary")
    }

    fn hit(&self) -> bool {
        self.marker.exists()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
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

/// A path git's shell accepts on every platform: forward slashes, no Windows
/// verbatim prefix.
fn shell_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    text.strip_prefix("//?/")
        .map_or(text.clone(), str::to_string)
}

fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

#[test]
fn init_status_and_local_only_never_run_a_repository_fsmonitor_hook() {
    let test = "init_status_and_local_only_never_run_a_repository_fsmonitor_hook";
    if !git_runs(test) {
        return;
    }
    let fixture = Fixture::new();
    let hook = format!("echo hit >> '{}' #", shell_path(&fixture.marker));
    fixture.git(&["config", "core.fsmonitor", &hook]);
    let _ = fixture.plain_git().arg("ls-files").output();
    if !fixture.hit() {
        assert!(
            std::env::var_os("CI").is_none(),
            "[{test}] CI must run this case: plain `git ls-files` ran no fsmonitor hook"
        );
        eprintln!("[{test}] skipped: plain `git ls-files` ran no fsmonitor hook");
        return;
    }
    fs::remove_file(&fixture.marker).unwrap();

    let init = fixture.codegraph(&["init", "-y", fixture.project_arg()]);
    assert_eq!(init.status.code(), Some(0), "{}", describe(&init));
    assert!(!fixture.hit(), "init ran the fsmonitor hook");

    let status = fixture.codegraph(&["status", fixture.project_arg()]);
    assert_eq!(status.status.code(), Some(0), "{}", describe(&status));
    assert!(!fixture.hit(), "status ran the fsmonitor hook");

    // Upstream's committed default, so `--local-only` asks git about it.
    let gitignore = fixture.project.join(".codegraph").join(".gitignore");
    fs::write(&gitignore, UPSTREAM_DEFAULT).unwrap();
    let local_only = fixture.codegraph(&["init", "-y", fixture.project_arg(), "--local-only"]);
    assert_eq!(
        local_only.status.code(),
        Some(0),
        "{}",
        describe(&local_only)
    );
    assert!(!fixture.hit(), "init --local-only ran the fsmonitor hook");
    assert_eq!(
        fs::read_to_string(&gitignore).unwrap(),
        "*\n",
        "git said the default is untracked: {}",
        describe(&local_only)
    );
}

/// Move a file's modification time a day ahead, so its stat no longer matches
/// git's index and `git status` compares its content, through its filter.
fn touch_future(path: &Path) {
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(SystemTime::now() + Duration::from_secs(86_400)))
        .unwrap_or_else(|error| panic!("touch {}: {error}", path.display()));
}

/// A `.gitattributes` that is gone from the work tree but still in git's
/// index applies all the same: `git status` reads the index copy and runs
/// the clean filter it names. A project in a subfolder of the work tree
/// cannot list one in a folder above it with a pathspec rooted at the
/// project, so such a file there is asked about by its own path. In each
/// case plain `git status` in the project runs the filter; `init` and
/// `status` never do.
#[test]
fn init_and_status_never_run_a_clean_filter_an_index_only_attributes_file_marks() {
    index_only_attributes_cases(
        "init_and_status_never_run_a_clean_filter_an_index_only_attributes_file_marks",
        &[],
    );
}

/// The same cases with `GIT_LITERAL_PATHSPECS=1` in the caller's
/// environment, which makes git read every pathspec as a plain file name:
/// the `:(glob)` and `:(top,literal)` ones that list the attributes files
/// would match nothing, and `git status` would run the filter.
#[test]
fn init_and_status_never_run_a_clean_filter_under_literal_pathspecs() {
    index_only_attributes_cases(
        "init_and_status_never_run_a_clean_filter_under_literal_pathspecs",
        &[("GIT_LITERAL_PATHSPECS", "1")],
    );
}

/// Each index-only `.gitattributes` case, with `env` added to the
/// environment of the plain `git status` control and of every `codegraph`.
fn index_only_attributes_cases(test: &str, env: &[(&str, &str)]) {
    if !git_runs(test) {
        return;
    }
    // (case, the `.gitattributes`, the project folder), relative to the work
    // tree; the project holds `src/a.ts`.
    let cases = [
        (
            "in the work-tree root above the project",
            ".gitattributes",
            "app",
        ),
        (
            "in a folder above the project",
            "app/.gitattributes",
            "app/web",
        ),
        (
            "in a folder of the project",
            "app/src/.gitattributes",
            "app",
        ),
    ];
    let mut failures = Vec::new();
    for (case, attributes, folder) in cases {
        let fixture = Fixture::new();
        let project = fixture.project.join(folder);
        let source = project.join("src").join("a.ts");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, "export const a = 1;\n").unwrap();
        let attributes = fixture.project.join(attributes);
        fs::create_dir_all(attributes.parent().unwrap()).unwrap();
        fs::write(&attributes, "* filter=evil\n").unwrap();
        // Byte- and case-exact on every runner (git sets `core.ignorecase`
        // on Windows and macOS), so only the attributes are a risk.
        for (key, value) in [
            ("core.autocrlf", "false"),
            ("core.ignorecase", "false"),
            ("core.precomposeunicode", "false"),
        ] {
            fixture.git(&["config", key, value]);
        }
        fixture.git(&["add", "-A"]);
        fixture.git(&["commit", "-q", "-m", "attributes"]);
        fs::remove_file(&attributes).unwrap();
        let clean = format!("echo hit >> '{}'; cat", shell_path(&fixture.marker));
        fixture.git(&["config", "filter.evil.clean", &clean]);
        touch_future(&source);

        // Without optional locks, as CodeGraph runs it: a plain `git status`
        // would refresh the index and leave nothing to compare.
        let _ = fixture
            .plain_git()
            .current_dir(&project)
            .envs(env.iter().copied())
            .args(["--no-optional-locks", "status", "--porcelain"])
            .output();
        if !fixture.hit() {
            assert!(
                std::env::var_os("CI").is_none(),
                "[{test}] CI must run this case: plain `git status` ran no clean filter ({case})"
            );
            eprintln!("[{test}] skipped ({case}): plain `git status` ran no clean filter");
            continue;
        }
        fs::remove_file(&fixture.marker).unwrap();

        let project_arg = project.to_str().expect("a UTF-8 temp path");
        let init = fixture.codegraph_with(&["init", "-y", project_arg], env);
        assert_eq!(init.status.code(), Some(0), "{case}: {}", describe(&init));
        if fixture.hit() {
            failures.push(format!("{case}: init ran the clean filter"));
            fs::remove_file(&fixture.marker).unwrap();
        }
        let status = fixture.codegraph_with(&["status", project_arg], env);
        assert_eq!(
            status.status.code(),
            Some(0),
            "{case}: {}",
            describe(&status)
        );
        if fixture.hit() {
            failures.push(format!("{case}: status ran the clean filter"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// How a case's `.gitattributes` escapes the attributes queries.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum Hidden {
    /// Committed, and still on disk.
    OnDisk,
    /// Committed, then removed from the work tree: git reads its index copy.
    IndexOnly,
    /// Never committed, and ignored by a `.gitignore` at the work-tree root.
    Ignored,
}

/// `git rev-parse` prints the project's prefix and the work-tree root one
/// per line, exactly as the folders are named. Line breaks in the name of a
/// folder above the project split those lines; a work tree whose name ends
/// in a carriage return loses it to a reader that takes `\r\n` as a line
/// end. Either way the `.gitattributes` that marks the project's files is
/// looked for in another folder. In each case plain `git status` in the
/// project runs the clean filter; `init` and `status` never do.
#[cfg(unix)]
#[test]
fn init_and_status_never_run_a_clean_filter_when_folder_names_break_the_lines_git_prints() {
    let test =
        "init_and_status_never_run_a_clean_filter_when_folder_names_break_the_lines_git_prints";
    if !git_runs(test) {
        return;
    }
    // (case, the work tree's folder name, the project folder in it, the
    // `.gitattributes`, relative to the work tree, and how it hides).
    let cases = [
        (
            "three line breaks above the project, on disk",
            "project",
            "a\nb\nc\nd/app",
            "a\nb\nc\nd/.gitattributes",
            Hidden::OnDisk,
        ),
        (
            "three line breaks above the project, index only",
            "project",
            "a\nb\nc\nd/app",
            "a\nb\nc\nd/.gitattributes",
            Hidden::IndexOnly,
        ),
        (
            "four line breaks above the project, on disk",
            "project",
            "a\nb\nc\nd\ne/app",
            "a\nb\nc\nd\ne/.gitattributes",
            Hidden::OnDisk,
        ),
        (
            "four line breaks above the project, index only",
            "project",
            "a\nb\nc\nd\ne/app",
            "a\nb\nc\nd\ne/.gitattributes",
            Hidden::IndexOnly,
        ),
        (
            "a work tree named with a closing carriage return",
            "w\r",
            "",
            "src/.gitattributes",
            Hidden::Ignored,
        ),
        (
            "a project in a work tree named with a closing carriage return",
            "w\r",
            "app",
            "app/src/.gitattributes",
            Hidden::Ignored,
        ),
    ];
    let mut failures = Vec::new();
    for (case, work_tree, folder, attributes, hidden) in cases {
        let fixture = Fixture::with_work_tree(work_tree);
        let project = folder
            .split('/')
            .filter(|segment| !segment.is_empty())
            .fold(fixture.project.clone(), |path, segment| path.join(segment));
        let source = project.join("src").join("a.ts");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, "export const a = 1;\n").unwrap();
        let attributes = fixture.project.join(attributes);
        fs::create_dir_all(attributes.parent().unwrap()).unwrap();
        for (key, value) in [
            ("core.autocrlf", "false"),
            ("core.ignorecase", "false"),
            ("core.precomposeunicode", "false"),
        ] {
            fixture.git(&["config", key, value]);
        }
        match hidden {
            Hidden::OnDisk | Hidden::IndexOnly => {
                fs::write(&attributes, "* filter=evil\n").unwrap();
                fixture.git(&["add", "-A"]);
                fixture.git(&["commit", "-q", "-m", "attributes"]);
                if matches!(hidden, Hidden::IndexOnly) {
                    fs::remove_file(&attributes).unwrap();
                }
            }
            Hidden::Ignored => {
                fs::write(fixture.project.join(".gitignore"), ".gitattributes\n").unwrap();
                fixture.git(&["add", "-A"]);
                fixture.git(&["commit", "-q", "-m", "ignore attributes"]);
                fs::write(&attributes, "* filter=evil\n").unwrap();
            }
        }
        let clean = format!("echo hit >> '{}'; cat", shell_path(&fixture.marker));
        fixture.git(&["config", "filter.evil.clean", &clean]);
        touch_future(&source);

        let _ = fixture
            .plain_git()
            .current_dir(&project)
            .args(["--no-optional-locks", "status", "--porcelain"])
            .output();
        if !fixture.hit() {
            assert!(
                std::env::var_os("CI").is_none(),
                "[{test}] CI must run this case: plain `git status` ran no clean filter ({case})"
            );
            eprintln!("[{test}] skipped ({case}): plain `git status` ran no clean filter");
            continue;
        }
        fs::remove_file(&fixture.marker).unwrap();

        let project_arg = project.to_str().expect("a UTF-8 temp path");
        let init = fixture.codegraph(&["init", "-y", project_arg]);
        assert_eq!(init.status.code(), Some(0), "{case}: {}", describe(&init));
        if fixture.hit() {
            failures.push(format!("{case}: init ran the clean filter"));
            fs::remove_file(&fixture.marker).unwrap();
        }
        let status = fixture.codegraph(&["status", project_arg]);
        assert_eq!(
            status.status.code(),
            Some(0),
            "{case}: {}",
            describe(&status)
        );
        if fixture.hit() {
            failures.push(format!("{case}: status ran the clean filter"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
