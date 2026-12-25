use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

const MARKER_BEGIN: &str = "# >>> codegraph sync hook >>>";
const MARKER_END: &str = "# <<< codegraph sync hook <<<";

pub type GitHookName = &'static str;
pub const DEFAULT_SYNC_HOOKS: &[GitHookName] = &["post-commit", "post-merge", "post-checkout"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHookResult {
    pub installed: Vec<String>,
    pub hooks_dir: Option<PathBuf>,
    pub skipped: Option<String>,
}

pub fn is_git_repo(project_root: impl AsRef<Path>) -> bool {
    git_output(
        project_root.as_ref(),
        &["rev-parse", "--is-inside-work-tree"],
    )
    .is_some_and(|out| out.trim() == "true")
}

/// Git repo-selection environment variables that, when inherited, make `git`
/// ignore the `current_dir` we set and instead operate on the ambient repo.
///
/// `codegraph` runs inside git hooks (`post-commit`/`post-merge`/`post-checkout`
/// run `codegraph sync`), where git exports these — most notably `GIT_DIR` and
/// `GIT_WORK_TREE`. Without clearing them, a query like "is THIS directory a
/// repo?" is answered for the hook's repo, not the directory we asked about.
/// Clearing them makes every git invocation resolve purely from its
/// `current_dir`, which is the intended semantics here (and also insulates the
/// test suite when it runs under a git pre-push hook).
pub(crate) const GIT_REPO_SELECTION_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// Git environment variables that change how git reads a pathspec or where
/// it reads attributes from. A caller may export them; [`git_command`]
/// removes them, so the pathspecs `git_pending` lists attributes files with
/// (`:(glob)**/.gitattributes`, `:(top,literal)<folder>/.gitattributes`)
/// match what they say, and attributes come only from the sources it checks.
/// `GIT_LITERAL_PATHSPECS=1` would make git read those pathspecs as file
/// names that match nothing; `GIT_ATTR_SOURCE` is the environment form of
/// `attr.tree`. CodeGraph writes the magic of every pathspec it passes, so
/// removing the others changes nothing it asks.
pub(crate) const GIT_CALLER_PATHSPEC_ENV: &[&str] = &[
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_ATTR_SOURCE",
];

/// Build a `git` [`Command`] rooted at `dir` that runs no program the
/// repository configures for git, the one way CodeGraph starts git
/// (`tests/git_hardening_guard.rs` checks the source for others):
///
/// - `-c core.fsmonitor=` turns the fsmonitor hook off, which every command
///   that reads the index would otherwise start. The value is empty, not
///   `false`: git 2.34 reads the setting as a path and runs `false` as the
///   hook (`fsmonitor.c` v2.34.1:151-163), and every git reads an empty value
///   as off;
/// - `--no-optional-locks` keeps `git status` from rewriting `.git/index`;
/// - `GIT_NO_LAZY_FETCH=1` keeps git 2.45 and later from fetching an object a
///   partial clone lacks, which runs the remote's upload-pack program. Older
///   git ignores it, so `git_pending` runs no command that reads objects in a
///   partial clone;
/// - `GIT_TERMINAL_PROMPT=0` and a null stdin: git never waits for an answer;
/// - the ambient repo-selection environment is stripped, so discovery happens
///   from `dir` alone, and there is no console window of its own on Windows;
/// - the caller's pathspec and attribute-source variables
///   ([`GIT_CALLER_PATHSPEC_ENV`]) are stripped, so the attributes checks in
///   `git_pending` see every source git reads.
///
/// A clean or process filter runs in spite of all this; `git_pending` skips
/// `git status` wherever a filter may be configured.
pub fn git_command(dir: &Path) -> Command {
    let mut cmd = Command::new(crate::git_pending::test_hooks::git_program());
    cmd.current_dir(dir)
        .args(["-c", "core.fsmonitor=", "--no-optional-locks"])
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    for var in GIT_REPO_SELECTION_ENV.iter().chain(GIT_CALLER_PATHSPEC_ENV) {
        cmd.env_remove(var);
    }
    hide_console_window(&mut cmd);
    cmd
}

/// Keep a child process from opening a console window of its own on Windows.
/// The daemon runs detached, with no console, so every console program it
/// starts (git above all) would get a new visible one that flashes once per
/// call, on daemon start and on every auto-sync (upstream #2280). A no-op
/// elsewhere.
pub fn hide_console_window(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// What git says about one file, as [`git_tracks`] asks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitTracking {
    /// The repository holding the file tracks it.
    Tracked,
    /// The repository holding the file does not track it, or no repository
    /// holds it.
    Untracked,
    /// Git gave no answer: it did not start, did not finish in time, or
    /// failed for another reason. A caller treats the file as tracked.
    Unknown,
}

/// How much of git's stderr [`git_tracks`] keeps; the rest is read and
/// dropped, so git never waits on a full pipe.
const TRACKING_STDERR_KEPT: u64 = 4 * 1024;

/// The line git starts with when it found no repository in a folder or any
/// folder above it, up to the root. Git that stopped earlier words it
/// otherwise, and those words do not count: "(or any parent up to mount
/// point …)" at a file system boundary, which [`git_tracks`] asks git to
/// cross, and, up to git 2.55, "not a git repository: <path>" for a `.git`
/// file naming a repository git cannot read (`READ_GITFILE_ERR_NOT_A_REPO`
/// in `setup.c`). A repository may hold the folder in both cases.
const NO_REPOSITORY: &str = "fatal: not a git repository (or any of the parent directories)";

/// Whether git tracks the entry `name` of the folder `dir`: `git ls-files
/// --error-unmatch -- <name>` run in `dir` by [`git_command`], under the
/// deadline of the other git calls
/// (`git_pending`), and killed at it. Git looks for the repository in every
/// folder above `dir`: across file systems (`GIT_DISCOVERY_ACROSS_FILESYSTEM`
/// set), so an index folder mounted on its own inside a checkout is still
/// in it, and past any `GIT_CEILING_DIRECTORIES` (removed), which could
/// otherwise stop it between `dir` and the repository. Exit 0 is
/// [`GitTracking::Tracked`]; exit 1, the name matching nothing git knows,
/// is [`GitTracking::Untracked`], and so is git finding no repository in
/// `dir` or above it (`NO_REPOSITORY`). Anything else is
/// [`GitTracking::Unknown`]: a repository git refuses to read (another
/// user's, say) or one a `.git` file names that git cannot open may still
/// track the file.
pub fn git_tracks(dir: &Path, name: &str) -> GitTracking {
    let mut command = git_command(dir);
    command
        .env("GIT_DISCOVERY_ACROSS_FILESYSTEM", "1")
        .env_remove("GIT_CEILING_DIRECTORIES");
    // Untranslated messages, so finding no repository is told apart from
    // the other fatal errors, which exit with the same 128. Should a later
    // git word it differently, the answer is Unknown, never Untracked.
    command.env("LC_ALL", "C").env_remove("LANGUAGE");
    command
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(name);
    tracking(command, crate::git_pending::GIT_TIMEOUT)
}

/// [`git_tracks`] for a prepared `command` and `timeout`.
fn tracking(mut command: Command, timeout: Duration) -> GitTracking {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let Ok(mut child) = command.spawn() else {
        return GitTracking::Unknown;
    };
    let deadline = Instant::now() + timeout;
    let (sender, said) = mpsc::channel();
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let read = (&mut stderr)
                .take(TRACKING_STDERR_KEPT)
                .read_to_end(&mut kept)
                .and_then(|_| std::io::copy(&mut stderr, &mut std::io::sink()));
            let _ = sender.send(read.map(|_| kept));
        });
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return GitTracking::Unknown;
            }
        }
    };
    match status.code() {
        Some(0) => GitTracking::Tracked,
        Some(1) => GitTracking::Untracked,
        Some(128) => {
            // A process git left behind may hold the pipe open: the wait
            // shares git's deadline.
            let left = deadline.saturating_duration_since(Instant::now());
            match said.recv_timeout(left) {
                Ok(Ok(text))
                    if String::from_utf8_lossy(&text)
                        .lines()
                        .any(|line| line.starts_with(NO_REPOSITORY)) =>
                {
                    GitTracking::Untracked
                }
                _ => GitTracking::Unknown,
            }
        }
        _ => GitTracking::Unknown,
    }
}

pub fn install_git_sync_hooks(project_root: impl AsRef<Path>) -> Result<GitHookResult> {
    let Some(hooks_dir) = git_hooks_dir(project_root.as_ref()) else {
        return Ok(skipped("not a git repository"));
    };
    fs::create_dir_all(&hooks_dir)
        .with_context(|| format!("create hooks dir {}", hooks_dir.display()))?;
    let block = marker_block();
    let mut installed = Vec::new();
    for hook in DEFAULT_SYNC_HOOKS {
        let file = hooks_dir.join(hook);
        let content = if file.exists() {
            let base = strip_marker_block(&fs::read_to_string(&file)?);
            let base = base.trim_end();
            if base.is_empty() {
                format!("#!/bin/sh\n{block}\n")
            } else {
                format!("{base}\n\n{block}\n")
            }
        } else {
            format!("#!/bin/sh\n{block}\n")
        };
        fs::write(&file, content)?;
        chmod_executable(&file);
        installed.push((*hook).to_string());
    }
    Ok(GitHookResult {
        installed,
        hooks_dir: Some(hooks_dir),
        skipped: None,
    })
}

pub fn remove_git_sync_hooks(project_root: impl AsRef<Path>) -> Result<GitHookResult> {
    let Some(hooks_dir) = git_hooks_dir(project_root.as_ref()) else {
        return Ok(skipped("not a git repository"));
    };
    let mut removed = Vec::new();
    for hook in DEFAULT_SYNC_HOOKS {
        let file = hooks_dir.join(hook);
        if !file.exists() {
            continue;
        }
        let original = fs::read_to_string(&file)?;
        if !original.contains(MARKER_BEGIN) {
            continue;
        }
        let stripped = strip_marker_block(&original);
        if effectively_empty(&stripped) {
            fs::remove_file(&file)?;
        } else {
            fs::write(&file, format!("{}\n", stripped.trim_end()))?;
            chmod_executable(&file);
        }
        removed.push((*hook).to_string());
    }
    Ok(GitHookResult {
        installed: removed,
        hooks_dir: Some(hooks_dir),
        skipped: None,
    })
}

pub fn is_sync_hook_installed(project_root: impl AsRef<Path>) -> bool {
    git_hooks_dir(project_root.as_ref()).is_some_and(|hooks_dir| {
        DEFAULT_SYNC_HOOKS.iter().any(|hook| {
            fs::read_to_string(hooks_dir.join(hook))
                .is_ok_and(|content| content.contains(MARKER_BEGIN))
        })
    })
}

fn git_hooks_dir(project_root: &Path) -> Option<PathBuf> {
    let out = git_output(project_root, &["rev-parse", "--git-path", "hooks"])?;
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    Some(if path.is_absolute() {
        path
    } else {
        project_root.join(path)
    })
}

fn git_output(project_root: &Path, args: &[&str]) -> Option<String> {
    git_command(project_root)
        .args(args)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).to_string())
}

fn marker_block() -> String {
    // Port of the upstream marker-delimited hook snippet from
    // `upstream sync/git-hooks.ts:74-85`.
    [
        MARKER_BEGIN,
        "# Keeps the CodeGraph index fresh while the live file watcher is off",
        "# (e.g. WSL2 /mnt drives). Runs in the background so it never blocks git.",
        "# Managed by codegraph; remove with `codegraph uninit` or delete this block.",
        "if command -v codegraph >/dev/null 2>&1; then",
        "  ( codegraph sync >/dev/null 2>&1 & ) >/dev/null 2>&1",
        "fi",
        MARKER_END,
    ]
    .join("\n")
}

fn strip_marker_block(content: &str) -> String {
    let mut kept = Vec::new();
    let mut in_block = false;
    for line in content.lines() {
        match line.trim() {
            MARKER_BEGIN => in_block = true,
            MARKER_END => in_block = false,
            _ if !in_block => kept.push(line),
            _ => {}
        }
    }
    kept.join("\n")
}

fn effectively_empty(content: &str) -> bool {
    content
        .lines()
        .map(str::trim)
        .all(|line| line.is_empty() || line.starts_with("#!"))
}

// `file` is only consumed by the Unix `set_mode` path; on Windows the cfg block
// is compiled out, so the parameter is intentionally unused there.
#[cfg_attr(not(unix), allow(unused_variables))]
fn chmod_executable(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(file) {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o755);
            let _ = fs::set_permissions(file, permissions);
        }
    }
}

fn skipped(reason: &str) -> GitHookResult {
    GitHookResult {
        installed: Vec::new(),
        hooks_dir: None,
        skipped: Some(reason.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::tests::TestDir;

    /// Run the real git: a test elsewhere in this binary may put a stand-in in
    /// its place ([`crate::git_pending::test_hooks::GIT_PROGRAM_LOCK`]), which
    /// [`git_command`] would start too.
    fn real_git() -> std::sync::RwLockReadGuard<'static, ()> {
        crate::git_pending::test_hooks::GIT_PROGRAM_LOCK
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Initialize a real git repo in `dir` via `git init`. Configures a local
    /// user so any commit-adjacent git command works; returns whether git init
    /// succeeded (tests skip themselves cleanly if git is unavailable).
    fn git_init(dir: &Path) -> bool {
        let ok = git_command(dir)
            .args(["init"])
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false);
        if ok {
            for args in [
                ["config", "user.email", "test@example.com"],
                ["config", "user.name", "Test"],
            ] {
                let _ = git_command(dir).args(args).output();
            }
        }
        ok
    }

    #[test]
    fn is_git_repo_true_inside_repo_false_outside() {
        let _git = real_git();
        let repo = TestDir::new("git-is-repo");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        assert!(
            is_git_repo(repo.path()),
            "an initialized repo is a git repo"
        );

        let plain = TestDir::new("git-not-repo");
        assert!(
            !is_git_repo(plain.path()),
            "a bare temp dir is not a git repo"
        );
    }

    #[test]
    fn install_then_detect_then_remove_sync_hooks_roundtrip() {
        let _git = real_git();
        let repo = TestDir::new("git-hooks-roundtrip");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }

        // Before install: no sync hook.
        assert!(!is_sync_hook_installed(repo.path()));

        // Install writes every DEFAULT_SYNC_HOOKS file with the marker block.
        let result = install_git_sync_hooks(repo.path()).unwrap();
        assert_eq!(result.installed.len(), DEFAULT_SYNC_HOOKS.len());
        assert!(result.hooks_dir.is_some());
        assert!(result.skipped.is_none());
        let hooks_dir = result.hooks_dir.clone().unwrap();
        for hook in DEFAULT_SYNC_HOOKS {
            let content = fs::read_to_string(hooks_dir.join(hook)).unwrap();
            assert!(content.contains(MARKER_BEGIN), "{hook} has begin marker");
            assert!(content.contains(MARKER_END), "{hook} has end marker");
            assert!(content.starts_with("#!/bin/sh"), "{hook} is a shell script");
        }

        assert!(is_sync_hook_installed(repo.path()));

        let removed = remove_git_sync_hooks(repo.path()).unwrap();
        assert_eq!(removed.installed.len(), DEFAULT_SYNC_HOOKS.len());
        assert!(!is_sync_hook_installed(repo.path()));
        for hook in DEFAULT_SYNC_HOOKS {
            assert!(
                !hooks_dir.join(hook).exists(),
                "{hook} file removed when only the marker block remained"
            );
        }
    }

    #[test]
    fn install_preserves_existing_hook_body_and_remove_keeps_it() {
        let _git = real_git();
        let repo = TestDir::new("git-hooks-preserve");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        let hooks_dir = git_hooks_dir(repo.path()).unwrap();
        fs::create_dir_all(&hooks_dir).unwrap();
        // A pre-existing post-commit hook with real user content.
        let existing = "#!/bin/sh\necho existing-user-hook\n";
        fs::write(hooks_dir.join("post-commit"), existing).unwrap();

        install_git_sync_hooks(repo.path()).unwrap();
        let after_install = fs::read_to_string(hooks_dir.join("post-commit")).unwrap();
        assert!(
            after_install.contains("echo existing-user-hook"),
            "install must preserve the user's existing hook body"
        );
        assert!(after_install.contains(MARKER_BEGIN));

        remove_git_sync_hooks(repo.path()).unwrap();
        let after_remove = fs::read_to_string(hooks_dir.join("post-commit")).unwrap();
        assert!(after_remove.contains("echo existing-user-hook"));
        assert!(!after_remove.contains(MARKER_BEGIN));
        assert!(hooks_dir.join("post-commit").exists());
    }

    #[test]
    fn install_idempotent_does_not_duplicate_marker_block() {
        let _git = real_git();
        let repo = TestDir::new("git-hooks-idempotent");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        install_git_sync_hooks(repo.path()).unwrap();
        install_git_sync_hooks(repo.path()).unwrap();
        let hooks_dir = git_hooks_dir(repo.path()).unwrap();
        let content = fs::read_to_string(hooks_dir.join("post-commit")).unwrap();
        assert_eq!(
            content.matches(MARKER_BEGIN).count(),
            1,
            "a second install must not duplicate the marker block"
        );
    }

    #[test]
    fn hook_ops_skip_when_not_a_git_repo() {
        let _git = real_git();
        let plain = TestDir::new("git-hooks-nonrepo");
        let install = install_git_sync_hooks(plain.path()).unwrap();
        assert!(install.installed.is_empty());
        assert!(install.hooks_dir.is_none());
        assert_eq!(install.skipped.as_deref(), Some("not a git repository"));

        let remove = remove_git_sync_hooks(plain.path()).unwrap();
        assert!(remove.installed.is_empty());
        assert_eq!(remove.skipped.as_deref(), Some("not a git repository"));

        assert!(!is_sync_hook_installed(plain.path()));
    }

    #[test]
    fn remove_is_noop_when_hooks_absent_or_lack_marker() {
        let _git = real_git();
        let repo = TestDir::new("git-hooks-remove-noop");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        // No hooks installed yet: remove touches nothing.
        let removed = remove_git_sync_hooks(repo.path()).unwrap();
        assert!(removed.installed.is_empty());

        // A hook file WITHOUT the marker is left untouched by remove.
        let hooks_dir = git_hooks_dir(repo.path()).unwrap();
        fs::create_dir_all(&hooks_dir).unwrap();
        let user_only = "#!/bin/sh\necho no-marker-here\n";
        fs::write(hooks_dir.join("post-commit"), user_only).unwrap();
        let removed = remove_git_sync_hooks(repo.path()).unwrap();
        assert!(
            removed.installed.is_empty(),
            "a marker-less hook is not counted as removed"
        );
        assert_eq!(
            fs::read_to_string(hooks_dir.join("post-commit")).unwrap(),
            user_only,
            "a marker-less hook body is preserved verbatim"
        );
    }

    #[test]
    fn strip_marker_block_removes_only_the_delimited_region() {
        let content = format!(
            "#!/bin/sh\necho keep-me\n{}\ninner\n{}\necho keep-tail\n",
            MARKER_BEGIN, MARKER_END
        );
        let stripped = strip_marker_block(&content);
        assert!(stripped.contains("echo keep-me"));
        assert!(stripped.contains("echo keep-tail"));
        assert!(!stripped.contains("inner"));
        assert!(!stripped.contains(MARKER_BEGIN));
        assert!(!stripped.contains(MARKER_END));
    }

    #[test]
    fn effectively_empty_recognizes_blank_and_shebang_only() {
        assert!(effectively_empty(""));
        assert!(effectively_empty("\n  \n"));
        assert!(effectively_empty("#!/bin/sh\n"));
        assert!(effectively_empty("#!/bin/sh\n   \n"));
        assert!(!effectively_empty("#!/bin/sh\necho hi\n"));
        assert!(!effectively_empty("echo hi\n"));
    }

    #[test]
    fn marker_block_is_well_formed() {
        let block = marker_block();
        assert!(block.starts_with(MARKER_BEGIN));
        assert!(block.ends_with(MARKER_END));
        assert!(block.contains("codegraph sync"));
    }

    #[test]
    fn install_removes_empty_hook_files_on_remove() {
        let _git = real_git();
        // A hook file that is JUST a shebang plus the marker collapses to empty
        // after stripping, so remove deletes the file entirely.
        let repo = TestDir::new("git-hooks-empty-remove");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        install_git_sync_hooks(repo.path()).unwrap();
        let hooks_dir = git_hooks_dir(repo.path()).unwrap();
        // post-merge was created with just shebang + marker.
        assert!(hooks_dir.join("post-merge").exists());
        remove_git_sync_hooks(repo.path()).unwrap();
        assert!(
            !hooks_dir.join("post-merge").exists(),
            "a shebang+marker-only hook is deleted on remove"
        );
    }

    #[test]
    fn git_tracks_a_file_in_the_index_and_not_one_outside_it() {
        let _git = real_git();
        let repo = TestDir::new("git-tracks");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        let dir = repo.path().join("sub");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("kept"), "kept\n").unwrap();
        fs::write(dir.join("new"), "new\n").unwrap();
        let added = git_command(repo.path())
            .args(["add", "--", "sub/kept"])
            .output()
            .unwrap();
        assert!(added.status.success(), "git add: {added:?}");

        assert_eq!(git_tracks(&dir, "kept"), GitTracking::Tracked);
        assert_eq!(git_tracks(&dir, "new"), GitTracking::Untracked);
        assert_eq!(git_tracks(&dir, "missing"), GitTracking::Untracked);
    }

    #[test]
    fn git_tracks_nothing_outside_a_repository() {
        let _git = real_git();
        let plain = TestDir::new("git-tracks-plain");
        let runs = git_command(plain.path())
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
        if !runs {
            eprintln!("skipping: git unavailable");
            return;
        }
        fs::write(plain.path().join("file"), "file\n").unwrap();
        assert_eq!(git_tracks(plain.path(), "file"), GitTracking::Untracked);
    }

    #[test]
    fn a_git_that_does_not_start_is_unknown() {
        let dir = TestDir::new("git-tracks-no-git");
        let mut command = Command::new(dir.path().join("no-such-git"));
        command.current_dir(dir.path());
        assert_eq!(
            tracking(command, Duration::from_secs(10)),
            GitTracking::Unknown
        );
    }

    /// `sh -c <script>` in place of git.
    #[cfg(unix)]
    fn stand_in(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[cfg(unix)]
    #[test]
    fn only_no_repository_among_the_fatal_errors_is_untracked() {
        let timeout = Duration::from_secs(10);
        assert_eq!(
            tracking(
                stand_in(
                    "echo 'fatal: not a git repository (or any of the parent directories): .git' >&2; exit 128"
                ),
                timeout
            ),
            GitTracking::Untracked
        );
        assert_eq!(
            tracking(
                stand_in(
                    "echo 'fatal: detected dubious ownership in repository at /x' >&2; exit 128"
                ),
                timeout
            ),
            GitTracking::Unknown
        );
        assert_eq!(
            tracking(stand_in("exit 128"), timeout),
            GitTracking::Unknown
        );
        assert_eq!(tracking(stand_in("exit 2"), timeout), GitTracking::Unknown);
    }

    /// Up to git 2.55 a `.git` file naming a repository git cannot read (a
    /// linked worktree whose main checkout moved, a submodule copied out)
    /// says "not a git repository: <path>": a repository holds the folder,
    /// and may track the file. Only git's words for finding no repository in
    /// the folder or any folder above it are Untracked.
    #[cfg(unix)]
    #[test]
    fn a_repository_git_cannot_read_is_unknown() {
        let timeout = Duration::from_secs(10);
        assert_eq!(
            tracking(
                stand_in("echo 'fatal: not a git repository: /x/.git/worktrees/y' >&2; exit 128"),
                timeout
            ),
            GitTracking::Unknown
        );
        assert_eq!(
            tracking(
                stand_in(
                    "echo 'fatal: not a git repository (or any of the parent directories): .git' >&2; exit 128"
                ),
                timeout
            ),
            GitTracking::Untracked
        );
    }

    /// Git that stopped looking at a file system boundary has not looked in
    /// the folders above it, where a repository may hold the folder: an
    /// index folder mounted on its own (a container volume, a tmpfs) inside
    /// a checkout.
    #[cfg(unix)]
    #[test]
    fn a_search_stopped_at_a_file_system_boundary_is_unknown() {
        assert_eq!(
            tracking(
                stand_in(
                    "printf 'fatal: not a git repository (or any parent up to mount point /x)\\nStopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).\\n' >&2; exit 128"
                ),
                Duration::from_secs(10)
            ),
            GitTracking::Unknown
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_git_that_does_not_finish_in_time_is_killed_and_unknown() {
        let started = Instant::now();
        // `exec`, so the process killed at the deadline is the one sleeping.
        assert_eq!(
            tracking(stand_in("exec sleep 30"), Duration::from_millis(200)),
            GitTracking::Unknown
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// Every git starts without the caller's pathspec and attribute-source
    /// variables, whatever the test process's own environment holds. The
    /// command is only built, never run.
    #[test]
    fn git_command_removes_the_callers_pathspec_and_attribute_source_variables() {
        let command = git_command(Path::new("."));
        let removed = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        for name in [
            "GIT_LITERAL_PATHSPECS",
            "GIT_GLOB_PATHSPECS",
            "GIT_NOGLOB_PATHSPECS",
            "GIT_ICASE_PATHSPECS",
            "GIT_ATTR_SOURCE",
        ] {
            assert!(removed.iter().any(|r| r == name), "{name}: {removed:?}");
        }
    }
}
