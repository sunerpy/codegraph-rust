//! Git never runs a program the repository being indexed configures.
//!
//! A repository's own configuration can name programs for git to run: an
//! fsmonitor hook (`core.fsmonitor`), which every command that reads the
//! index starts; a clean filter (`filter.<driver>.clean`) for the files a
//! `.gitattributes`, `info/attributes` or `attr.tree` marks, which `git
//! status` runs on each file whose stat changed, a submodule's included; and,
//! in a partial clone, the upload-pack program (`remote.<name>.uploadpack`)
//! of the fetch git starts for an object it lacks. CodeGraph runs git in the
//! projects it indexes, a repository just unpacked from an archive among
//! them, so none of these may run.
//!
//! Each case first shows with plain git that its program runs and writes the
//! marker file (outside the work tree), then that the git CodeGraph runs
//! never writes it. Every git here, CodeGraph's included, runs with no system
//! or global configuration.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use codegraph_core::IndexPaths;
use codegraph_extract::ExtractOptions;
use codegraph_store::Store;
use codegraph_watch::{
    GIT_PENDING_KEY, GitIndexCapture, GitTracking, PendingSource, git_command, git_pending_hooks,
    git_tracks, pending_full_inventory, pending_project_changes_detailed, sync_project_once,
};

/// Repository-selection variables a git hook exports; a test repo must ignore
/// the ambient one (the pre-push hook runs this suite).
const GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// The writer hooks and the git program are process-global: tests that set
/// them, or that depend on them being unset, run one at a time.
static HOOKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What a test holds while it runs: [`HOOKS`], and an empty
/// `XDG_CONFIG_HOME` and global config file of its own, so no global git
/// attributes or configuration leak in. The folder is removed when the test
/// ends, before the lock is released.
struct Isolated {
    home: PathBuf,
    _hooks: std::sync::MutexGuard<'static, ()>,
}

impl Drop for Isolated {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn hooks_guard() -> Isolated {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let hooks = HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let home = std::env::temp_dir().join(format!(
        "cg_git_hardening_xdg_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // Owned before anything can fail, so a failure still removes it.
    let isolated = Isolated {
        home,
        _hooks: hooks,
    };
    fs::create_dir_all(&isolated.home).unwrap();
    let global = isolated.home.join("gitconfig");
    fs::write(&global, "").unwrap();
    // SAFETY: every test here holds `HOOKS`, so none runs alongside.
    unsafe {
        // A system attributes file (Git for Windows ships one) or a global
        // one would make every case decline before git runs at all.
        std::env::set_var("GIT_ATTR_NOSYSTEM", "1");
        std::env::set_var("XDG_CONFIG_HOME", &isolated.home);
        // No configuration from the machine: only the repository's own
        // names a program, for the test's git and CodeGraph's alike.
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GIT_CONFIG_GLOBAL", &global);
    }
    isolated
}

/// Skip a case this git cannot run, saying why on stderr. CI runs a current
/// git, so a skip there fails the case instead of passing it silently.
fn skip(reason: &str) {
    assert!(
        std::env::var_os("CI").is_none(),
        "CI must run this case: {reason}"
    );
    eprintln!("skipped: {reason}");
}

/// Why this git cannot run a case that needs `needs` from git `major.minor`,
/// or `None` when it can.
fn git_older_than(major: u32, minor: u32, needs: &str) -> Option<String> {
    let Ok(output) = Command::new("git").arg("--version").output() else {
        return Some("git is not installed".to_string());
    };
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    // `git version 2.56.0`, `2.39.3 (Apple Git-146)`, `2.45.2.windows.1`.
    let version = text.strip_prefix("git version ").and_then(|rest| {
        let mut numbers = rest.split('.');
        let major = numbers.next()?.parse::<u32>().ok()?;
        let minor = numbers.next()?.parse::<u32>().ok()?;
        Some((major, minor))
    });
    match version {
        None => Some(format!("cannot read a git version from {text:?}")),
        Some((found_major, found_minor)) if (found_major, found_minor) < (major, minor) => Some(
            format!("git {found_major}.{found_minor} predates {needs} ({major}.{minor})"),
        ),
        Some(_) => None,
    }
}

/// A path git and its shell accept on every platform: no Windows verbatim
/// prefix, forward slashes.
fn git_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    text.strip_prefix("//?/")
        .map_or(text.clone(), str::to_string)
}

/// Plain git in `dir`, without the ambient repository selection.
fn plain_git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(dir);
    for var in GIT_ENV {
        command.env_remove(var);
    }
    command
}

/// Run git in `dir` as a test repository's author; its stdout. Panics when
/// git fails.
fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = plain_git(dir)
        .args([
            "-c",
            "user.name=cg",
            "-c",
            "user.email=cg@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Move a file's modification time a day ahead, so its stat no longer matches
/// git's index and `git status` compares its content, through its filter.
fn touch_future(path: &Path) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    file.set_modified(SystemTime::now() + Duration::from_secs(86_400))
        .unwrap();
}

/// A scratch folder holding a work tree (`root`), and the marker file the
/// repository's programs write, beside it.
struct Repo {
    base: PathBuf,
    root: PathBuf,
    marker: PathBuf,
}

impl Repo {
    /// An empty repository; `None`, saying why, when git does not run here.
    fn new(tag: &str) -> Option<Self> {
        Self::with_work_tree(tag, "work")
    }

    /// [`Repo::new`] with its work tree in a folder named `name`.
    fn with_work_tree(tag: &str, name: &str) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let runs = plain_git(&std::env::temp_dir())
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
        if !runs {
            skip("git is not installed");
            return None;
        }
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "cg_git_hardening_{tag}_{}_{nanos}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(base.join(name)).unwrap();
        let base = base.canonicalize().unwrap();
        let repo = Self {
            root: base.join(name),
            marker: base.join("marker"),
            base,
        };
        repo.git(&["init", "-q", "."]);
        // Keep the index itself out of every commit, as a project does.
        fs::write(repo.root.join(".git/info/exclude"), ".codegraph/\n").unwrap();
        // The same byte- and case-exact git on every runner, so only what a
        // case sets is a risk.
        for (key, value) in [
            ("core.autocrlf", "false"),
            ("core.ignorecase", "false"),
            ("core.precomposeunicode", "false"),
        ] {
            repo.git(&["config", key, value]);
        }
        Some(repo)
    }

    /// [`Repo::new`] holding `src/a.ts` and `src/b.ts`, committed.
    fn committed(tag: &str) -> Option<Self> {
        let repo = Self::new(tag)?;
        repo.write("src/a.ts", "export const a = 1;\n");
        repo.write("src/b.ts", "export const b = 1;\n");
        repo.commit("init");
        Some(repo)
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.root, args)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
    }

    /// A shell command appending to the marker, for a git config value.
    fn hit_command(&self) -> String {
        format!("echo hit >> '{}'", git_path(&self.marker))
    }

    fn hit(&self) -> bool {
        self.marker.exists()
    }

    /// Plain git with `args` in `dir` must write the marker: the case's
    /// program runs. The marker is removed again; `false`, after [`skip`],
    /// when this git does not run it.
    fn control_in(&self, dir: &Path, args: &[&str], what: &str) -> bool {
        let _ = fs::remove_file(&self.marker);
        let _ = plain_git(dir).args(args).output();
        let ran = self.hit();
        let _ = fs::remove_file(&self.marker);
        if !ran {
            skip(&format!(
                "plain `git {}` did not run {what}",
                args.join(" ")
            ));
        }
        ran
    }

    fn control(&self, args: &[&str], what: &str) -> bool {
        self.control_in(&self.root, args, what)
    }

    /// A full sync; on a fresh project it builds the index.
    fn sync(&self) {
        sync_project_once(&self.root).expect("full sync");
    }

    fn begin(&self) -> Option<GitIndexCapture> {
        GitIndexCapture::begin(&self.root, &ExtractOptions::default())
    }

    fn store(&self) -> Store {
        store_of(&self.root)
    }

    /// The folder of the work tree at `prefix` (`""` or `app/`).
    fn folder(&self, prefix: &str) -> PathBuf {
        prefix
            .split('/')
            .filter(|segment| !segment.is_empty())
            .fold(self.root.clone(), |path, segment| path.join(segment))
    }

    fn pending_source(&self) -> PendingSource {
        pending_project_changes_detailed(&self.root, &self.store())
            .expect("pending")
            .1
    }

    /// What went wrong in the capture, the full build and the pending check
    /// of the project at `project`: each must leave the marker unwritten,
    /// the capture must not run, and the full inventory must answer.
    #[cfg(unix)]
    fn filter_runs(&self, project: &Path, label: &str) -> Vec<String> {
        let mut failures = Vec::new();
        let mut ran = |step: &str| {
            if self.hit() {
                failures.push(format!("{label}: the {step} ran the clean filter"));
                let _ = fs::remove_file(&self.marker);
            }
        };
        let capture = GitIndexCapture::begin(project, &ExtractOptions::default());
        ran("capture");
        sync_project_once(project).expect("full sync");
        ran("full build");
        let source = pending_project_changes_detailed(project, &store_of(project))
            .expect("pending")
            .1;
        ran("pending check");
        if capture.is_some() {
            failures.push(format!("{label}: the capture ran"));
        }
        if source != PendingSource::FullInventory {
            failures.push(format!("{label}: {source:?} answered"));
        }
        failures
    }

    fn record(&self) -> Option<serde_json::Value> {
        self.store()
            .get_project_metadata(GIT_PENDING_KEY)
            .unwrap()
            .map(|value| serde_json::from_str(&value).unwrap())
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// The index of the project at `project`, opened to read.
fn store_of(project: &Path) -> Store {
    let paths =
        IndexPaths::resolve(project, std::env::var("CODEGRAPH_DIR").ok().as_deref()).unwrap();
    Store::open_for_read(&paths, Instant::now() + Duration::from_secs(30), || false)
        .expect("open the index")
}

/// Start a just-written executable once, retrying while the kernel reports it
/// busy, then stop it: another thread of this test binary may fork while the
/// file is still open for writing, and the child holds the descriptor until
/// it execs.
#[cfg(unix)]
fn wait_until_executable(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match Command::new(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("cannot run {}: {error}", path.display()),
        }
    }
}

/// A stand-in git script at `path`, ready to run.
#[cfg(unix)]
fn stand_in(path: &Path, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    wait_until_executable(path);
    path.to_path_buf()
}

/// Run `body` with `program` as the git CodeGraph runs, restoring git after.
#[cfg(unix)]
fn with_git_program<T>(program: &Path, body: impl FnOnce() -> T) -> T {
    git_pending_hooks::set_git_program(Some(program.to_path_buf()));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
    git_pending_hooks::set_git_program(None);
    outcome.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// A repository's `core.fsmonitor` hook runs in every git command that reads
/// the index. CodeGraph's git turns it off, in the folder check of `init
/// --local-only`, in what a full build captures and in the fast path, which
/// still answers.
#[test]
fn a_repository_fsmonitor_hook_never_runs() {
    let _hooks = hooks_guard();
    let Some(repo) = Repo::committed("fsmonitor") else {
        return;
    };
    // A record for the fast path, made before the hook exists.
    repo.sync();
    let hook = format!("{} #", repo.hit_command());
    repo.git(&["config", "core.fsmonitor", &hook]);
    if !repo.control(&["ls-files"], "the core.fsmonitor hook") {
        return;
    }

    assert_eq!(
        git_tracks(&repo.root.join("src"), "a.ts"),
        GitTracking::Tracked
    );
    assert!(!repo.hit(), "git_tracks ran the fsmonitor hook");

    let capture = repo.begin();
    assert!(
        !repo.hit(),
        "the capture of a full build ran the fsmonitor hook"
    );
    assert!(capture.is_some(), "an fsmonitor hook is no conversion risk");

    let source = repo.pending_source();
    assert!(!repo.hit(), "the fast path ran the fsmonitor hook");
    assert_eq!(source, PendingSource::GitFastPath);

    // Each command CodeGraph runs that reads the index, on its own.
    let src = repo.root.join("src");
    for (dir, args) in [
        (
            &repo.root,
            &["ls-files", "-s", "-v", "-z", "--full-name", "--", "."][..],
        ),
        (
            &repo.root,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "-uall",
                "--ignore-submodules=none",
                "--",
                ".",
            ][..],
        ),
        (&src, &["check-ignore", "-q", "--", "."][..]),
        (
            &repo.root,
            &[
                "ls-files",
                "--full-name",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
                ":(glob)**/.gitattributes",
            ][..],
        ),
        (
            &repo.root,
            &[
                "ls-files",
                "--full-name",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "--",
                ".",
            ][..],
        ),
    ] {
        let ran = git_command(dir).args(args).output().expect("run git");
        assert!(
            !repo.hit(),
            "git_command {args:?} ran the fsmonitor hook: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
    }
}

/// Make a case's repository; the file whose stat it changes, or `None`, after
/// [`skip`], when this git cannot run the case.
type Setup = fn(&Repo) -> Option<&'static str>;

/// A clean filter runs in `git status` for each marked file whose stat
/// changed. A full build captures nothing (and the full inventory answers
/// later) wherever a filter may be marked: a committed `.gitattributes`, one
/// git ignores beside a tracked file in an ignored folder, and `attr.tree`.
#[test]
fn a_clean_filter_stops_the_capture_before_git_status() {
    let _hooks = hooks_guard();
    let cases: [(&str, Setup); 3] = [
        ("a committed .gitattributes", |repo| {
            repo.write(".gitattributes", "* filter=evil\n");
            repo.write("src/a.ts", "export const a = 1;\n");
            repo.commit("init");
            Some("src/a.ts")
        }),
        ("an ignored .gitattributes beside a tracked file", |repo| {
            repo.write(".gitignore", "gen/\n");
            repo.write("gen/keep.ts", "export const k = 1;\n");
            repo.git(&["add", ".gitignore"]);
            repo.git(&["add", "-f", "gen/keep.ts"]);
            repo.commit("init");
            repo.write("gen/.gitattributes", "* filter=evil\n");
            Some("gen/keep.ts")
        }),
        ("attr.tree", |repo| {
            if let Some(reason) = git_older_than(2, 43, "attr.tree") {
                skip(&reason);
                return None;
            }
            repo.write(".gitattributes", "* filter=evil\n");
            repo.write("src/a.ts", "export const a = 1;\n");
            repo.commit("with attributes");
            let tree = repo.git(&["rev-parse", "HEAD^{tree}"]).trim().to_string();
            repo.git(&["rm", "-q", ".gitattributes"]);
            repo.commit("without attributes");
            repo.git(&["config", "attr.tree", &tree]);
            Some("src/a.ts")
        }),
    ];
    for (label, setup) in cases {
        let Some(repo) = Repo::new("filter") else {
            return;
        };
        let Some(file) = setup(&repo) else {
            continue;
        };
        let clean = format!("{}; cat", repo.hit_command());
        repo.git(&["config", "filter.evil.clean", &clean]);
        touch_future(&repo.root.join(file));
        if !repo.control(
            &["--no-optional-locks", "status", "--porcelain"],
            &format!("the clean filter ({label})"),
        ) {
            continue;
        }

        let capture = repo.begin();
        assert!(!repo.hit(), "{label}: the capture ran the clean filter");
        assert!(capture.is_none(), "{label}: a filter may convert content");
    }
}

/// `git status` without `--ignore-submodules` runs `git status` in each
/// submodule, and with it the submodule's clean filter. The fast path never
/// answers for a repository with submodules, so a full build records one
/// without running `git status`.
#[test]
fn a_submodule_clean_filter_never_runs() {
    let _hooks = hooks_guard();
    let Some(source) = Repo::new("submodule-source") else {
        return;
    };
    source.write(".gitattributes", "* filter=evil\n");
    source.write("lib.ts", "export const lib = 1;\n");
    source.commit("lib");
    let Some(host) = Repo::committed("submodule-host") else {
        return;
    };
    host.git(&["submodule", "add", "-q", &git_path(&source.root), "sub"]);
    host.commit("submodule");
    let clean = format!("{}; cat", host.hit_command());
    git_in(
        &host.root.join("sub"),
        &["config", "filter.evil.clean", &clean],
    );
    touch_future(&host.root.join("sub/lib.ts"));
    if !host.control(
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--ignore-submodules=none",
        ],
        "the submodule's clean filter",
    ) {
        return;
    }

    let capture = host.begin();
    assert!(!host.hit(), "the capture ran the submodule's clean filter");
    assert!(
        capture.is_some(),
        "a repository with submodules is captured"
    );
    host.sync();
    assert!(
        !host.hit(),
        "the full build ran the submodule's clean filter"
    );
    assert_eq!(
        host.record().expect("a record")["submodules"],
        serde_json::json!(true)
    );
    assert_eq!(host.pending_source(), PendingSource::FullInventory);
    assert!(
        !host.hit(),
        "the pending check ran the submodule's clean filter"
    );
}

/// A `.gitattributes` git ignores with no tracked file in its folder or below
/// (a package's own, under `node_modules/`) applies to nothing git compares:
/// the fast path still answers.
#[test]
fn an_ignored_attributes_file_beside_no_tracked_file_keeps_the_fast_path() {
    let _hooks = hooks_guard();
    let Some(repo) = Repo::new("ignored-attributes") else {
        return;
    };
    repo.write(".gitignore", "node_modules/\n");
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.commit("init");
    repo.write("node_modules/pkg/.gitattributes", "* text\n");
    repo.write("node_modules/pkg/index.js", "module.exports = 1;\n");
    repo.sync();
    assert!(repo.record().is_some(), "the full build made a record");
    assert_eq!(repo.pending_source(), PendingSource::GitFastPath);
    repo.write("src/a.ts", "export const a = 2;\n");
    assert_eq!(repo.pending_source(), PendingSource::GitFastPath);
}

/// Mark every file with the clean filter that writes the marker, and move
/// `file`'s modification time ahead, so `git status` runs the filter on it.
#[cfg(unix)]
fn arm_clean_filter(repo: &Repo, file: &Path) {
    let clean = format!("{}; cat", repo.hit_command());
    repo.git(&["config", "filter.evil.clean", &clean]);
    touch_future(file);
}

/// `git rev-parse` prints the project's prefix and the work-tree root one
/// per line, exactly as the folders are named. A folder above the project
/// whose name holds line breaks splits those lines, and every path read from
/// them after the break is another one: the `.gitattributes` in that folder,
/// on disk or only in git's index, is looked for elsewhere. The capture
/// refuses before `git status` runs the clean filter it marks.
#[cfg(unix)]
#[test]
fn a_folder_name_with_line_breaks_above_the_project_runs_no_clean_filter() {
    let _hooks = hooks_guard();
    let mut failures = Vec::new();
    for folder in ["a\nb\nc\nd", "a\nb\nc\nd\ne"] {
        for index_only in [false, true] {
            let label = format!(
                "{folder:?}, {}",
                if index_only { "index only" } else { "on disk" }
            );
            let Some(repo) = Repo::new("line-breaks") else {
                return;
            };
            let project = repo.root.join(folder).join("app");
            repo.write(&format!("{folder}/.gitattributes"), "* filter=evil\n");
            repo.write(&format!("{folder}/app/src/a.ts"), "export const a = 1;\n");
            repo.commit("init");
            if index_only {
                fs::remove_file(repo.root.join(folder).join(".gitattributes")).unwrap();
            }
            arm_clean_filter(&repo, &project.join("src").join("a.ts"));
            if !repo.control_in(
                &project,
                &["--no-optional-locks", "status", "--porcelain"],
                &format!("the clean filter ({label})"),
            ) {
                continue;
            }
            failures.extend(repo.filter_runs(&project, &label));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A work tree whose folder name ends in a carriage return: git prints it as
/// it is, and a reader that takes the `\r\n` as a line end drops the `\r`,
/// naming another folder, where no ignored `.gitattributes` is found beside
/// the tracked file it marks. The capture refuses before `git status` runs
/// its clean filter, for a project at the work-tree root and in a folder of
/// it.
#[cfg(unix)]
#[test]
fn a_work_tree_name_ending_in_a_carriage_return_runs_no_clean_filter() {
    let _hooks = hooks_guard();
    let mut failures = Vec::new();
    for prefix in ["", "app/"] {
        let label = format!("project at {prefix:?}");
        let Some(repo) = Repo::with_work_tree("carriage-return", "w\r") else {
            return;
        };
        let project = repo.folder(prefix);
        repo.write(".gitignore", ".gitattributes\n");
        repo.write(&format!("{prefix}src/a.ts"), "export const a = 1;\n");
        repo.commit("init");
        repo.write(&format!("{prefix}src/.gitattributes"), "* filter=evil\n");
        arm_clean_filter(&repo, &project.join("src").join("a.ts"));
        if !repo.control_in(
            &project,
            &["--no-optional-locks", "status", "--porcelain"],
            &format!("the clean filter ({label})"),
        ) {
            continue;
        }
        failures.extend(repo.filter_runs(&project, &label));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The layouts of the two cases above with plain names, and no attributes:
/// the work tree git reports holds the project, so the fast path answers.
#[test]
fn a_project_in_a_plainly_named_work_tree_keeps_the_fast_path() {
    let _hooks = hooks_guard();
    for prefix in ["", "app/", "abcd/app/"] {
        let Some(repo) = Repo::with_work_tree("plain-names", "w") else {
            return;
        };
        let project = repo.folder(prefix);
        repo.write(&format!("{prefix}src/a.ts"), "export const a = 1;\n");
        repo.commit("init");
        sync_project_once(&project).expect("full sync");
        let store = store_of(&project);
        let (_, source) = pending_project_changes_detailed(&project, &store).expect("pending");
        assert_eq!(source, PendingSource::GitFastPath, "{prefix:?}");
        repo.write(&format!("{prefix}src/a.ts"), "export const a = 2;\n");
        let (changes, source) =
            pending_project_changes_detailed(&project, &store).expect("pending");
        assert_eq!(source, PendingSource::GitFastPath, "{prefix:?}");
        assert_eq!(changes.modified, ["src/a.ts"], "{prefix:?}");
    }
}

/// A project reached through a link is the folder git reports, though the
/// two are spelled differently: the capture still runs.
#[cfg(unix)]
#[test]
fn a_project_reached_through_a_link_is_still_captured() {
    let _hooks = hooks_guard();
    let Some(repo) = Repo::committed("link") else {
        return;
    };
    let link = repo.base.join("link");
    std::os::unix::fs::symlink(&repo.root, &link).unwrap();
    for project in [link.clone(), link.join("src")] {
        assert!(
            GitIndexCapture::begin(&project, &ExtractOptions::default()).is_some(),
            "{}",
            project.display()
        );
    }
}

/// A repository whose `core.worktree` names another folder: run in the
/// project, git reports that folder's work tree, whose status says nothing
/// about the project's files. A file added to the project is then no
/// candidate, so the fast path declines and the full inventory, which finds
/// it, answers.
#[test]
fn a_work_tree_configured_elsewhere_leaves_the_answer_to_the_full_inventory() {
    let _hooks = hooks_guard();
    let Some(repo) = Repo::committed("configured-work-tree") else {
        return;
    };
    let elsewhere = repo.base.join("elsewhere");
    for file in ["a.ts", "b.ts"] {
        fs::create_dir_all(elsewhere.join("src")).unwrap();
        fs::copy(
            repo.root.join("src").join(file),
            elsewhere.join("src").join(file),
        )
        .unwrap();
    }
    repo.git(&["config", "core.worktree", &git_path(&elsewhere)]);
    let reported = repo.git(&["rev-parse", "--show-toplevel"]);
    assert!(
        reported.trim_end().ends_with("/elsewhere"),
        "git reports the other work tree: {reported:?}"
    );
    repo.sync();
    repo.write("src/c.ts", "export const c = 1;\n");
    let store = repo.store();
    let (changes, source) = pending_project_changes_detailed(&repo.root, &store).expect("pending");
    let full = pending_full_inventory(&repo.root, &store).expect("full inventory");
    assert_eq!(full.added, ["src/c.ts"]);
    assert_eq!(source, PendingSource::FullInventory);
    assert_eq!(changes, full);
}

/// Turn the committed repository into a partial clone of a remote that is not
/// there, whose upload-pack program writes the marker, and remove HEAD's
/// trees: reading them makes git fetch them.
fn make_partial_clone(repo: &Repo) {
    // `<mode> <type> <object>\t<path>`.
    let listing = repo.git(&["ls-tree", "-r", "-t", "HEAD"]);
    let mut objects = listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (_, kind, object) = (fields.next()?, fields.next()?, fields.next()?);
            (kind == "tree").then(|| object.to_string())
        })
        .collect::<Vec<_>>();
    objects.push(repo.git(&["rev-parse", "HEAD^{tree}"]).trim().to_string());
    for object in objects {
        let loose = repo
            .root
            .join(".git/objects")
            .join(&object[..2])
            .join(&object[2..]);
        // Git writes loose objects read-only, which Windows will not delete.
        #[cfg(windows)]
        {
            let mut permissions = fs::metadata(&loose).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(&loose, permissions).unwrap();
        }
        fs::remove_file(&loose).unwrap();
    }
    let missing = repo.base.join("no-such-remote");
    let upload_pack = format!("{} #", repo.hit_command());
    for (key, value) in [
        ("core.repositoryformatversion", "1"),
        ("extensions.partialClone", "origin"),
        ("remote.origin.url", &git_path(&missing)),
        ("remote.origin.uploadpack", &upload_pack),
    ] {
        repo.git(&["config", key, value]);
    }
}

/// Git fetches an object a partial clone lacks from its promisor remote,
/// running programs the repository names. Neither a full build's capture nor
/// the fast path reads an object there, whether or not git honours
/// `GIT_NO_LAZY_FETCH` (git 2.45 and later), and the fast path declines.
#[test]
fn a_partial_clone_never_fetches() {
    let _hooks = hooks_guard();
    let Some(repo) = Repo::committed("partial-clone") else {
        return;
    };
    // A record for the fast path, made while every object is there.
    repo.sync();
    make_partial_clone(&repo);
    if !repo.control(&["ls-tree", "-r", "HEAD"], "the lazy fetch") {
        return;
    }

    let source = repo.pending_source();
    assert!(!repo.hit(), "the fast path fetched");
    assert_eq!(source, PendingSource::FullInventory);
    let capture = repo.begin();
    assert!(!repo.hit(), "the capture of a full build fetched");
    assert!(capture.is_none(), "a partial clone is not captured");

    // A git older than 2.45 knows no `GIT_NO_LAZY_FETCH`.
    #[cfg(unix)]
    {
        let older = stand_in(
            &repo.base.join("git-without-no-lazy-fetch"),
            "#!/bin/sh\nunset GIT_NO_LAZY_FETCH\nexec git \"$@\"\n",
        );
        let (source, capture) = with_git_program(&older, || (repo.pending_source(), repo.begin()));
        assert!(
            !repo.hit(),
            "a git without GIT_NO_LAZY_FETCH fetched for the fast path or the capture"
        );
        assert_eq!(source, PendingSource::FullInventory);
        assert!(capture.is_none());
    }
}

/// From git 2.45, the builder alone keeps git from fetching an object a
/// partial clone lacks (`GIT_NO_LAZY_FETCH`); [`a_partial_clone_never_fetches`]
/// covers older git, which needs CodeGraph's own check.
#[test]
fn the_builder_alone_turns_lazy_fetch_off() {
    let _hooks = hooks_guard();
    if let Some(reason) = git_older_than(2, 45, "GIT_NO_LAZY_FETCH") {
        eprintln!("not run: {reason}");
        return;
    }
    let Some(repo) = Repo::committed("builder-lazy-fetch") else {
        return;
    };
    make_partial_clone(&repo);
    if !repo.control(&["ls-tree", "-r", "HEAD"], "the lazy fetch") {
        return;
    }
    for args in [
        &["ls-tree", "-r", "HEAD"][..],
        &["status", "--porcelain"][..],
    ] {
        let ran = git_command(&repo.root)
            .args(args)
            .output()
            .expect("run git");
        assert!(!repo.hit(), "git_command {args:?} fetched");
        assert!(!ran.status.success(), "{args:?} read no missing object");
    }
}

/// A submodule that appears while a full build runs carries filters `git
/// status` would run; the record is dropped instead of being written after
/// another `git status`.
#[test]
fn a_submodule_added_during_the_build_drops_the_record() {
    let _hooks = hooks_guard();
    let Some(source) = Repo::new("added-submodule-source") else {
        return;
    };
    source.write(".gitattributes", "* filter=evil\n");
    source.write("lib.ts", "export const lib = 1;\n");
    source.commit("lib");
    let Some(host) = Repo::committed("added-submodule-host") else {
        return;
    };
    let source_path = git_path(&source.root);
    let clean = format!("{}; cat", host.hit_command());
    let host_root = host.root.clone();
    git_pending_hooks::set_before_git_record(Some(Box::new(move |_| {
        git_in(&host_root, &["submodule", "add", "-q", &source_path, "sub"]);
        git_in(
            &host_root.join("sub"),
            &["config", "filter.evil.clean", &clean],
        );
        touch_future(&host_root.join("sub/lib.ts"));
    })));
    let synced = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host.sync()));
    git_pending_hooks::set_before_git_record(None);
    if let Err(panic) = synced {
        std::panic::resume_unwind(panic);
    }
    let ran = host.hit();
    let record = host.record();
    // The filter does run for plain git, after the fact.
    if !host.control(
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--ignore-submodules=none",
        ],
        "the submodule's clean filter",
    ) {
        return;
    }
    assert!(!ran, "the record ran the new submodule's clean filter");
    assert!(record.is_none(), "a record survived: {record:?}");
}

/// Every git CodeGraph runs turns fsmonitor, optional locks, lazy fetches and
/// prompts off and reads nothing from stdin, and its diff runs no external
/// diff or textconv program: a wrapper in git's place logs each call.
#[cfg(target_os = "linux")]
#[test]
fn every_git_run_carries_the_hardening() {
    let _hooks = hooks_guard();
    let Some(repo) = Repo::committed("argv") else {
        return;
    };
    let log = repo.base.join("calls.log");
    let wrapper = stand_in(
        &repo.base.join("logging-git"),
        &format!(
            "#!/bin/sh\n{{\n  printf 'argv'\n  for a in \"$@\"; do printf '\\037%s' \"$a\"; done\n  printf '\\036lazy=%s\\036prompt=%s\\036stdin=%s\\n' \"${{GIT_NO_LAZY_FETCH-unset}}\" \"${{GIT_TERMINAL_PROMPT-unset}}\" \"$(readlink /proc/self/fd/0)\"\n}} >> '{}'\nexec git \"$@\"\n",
            log.display()
        ),
    );
    let _ = fs::remove_file(&log);
    with_git_program(&wrapper, || {
        repo.sync();
        repo.write("src/a.ts", "export const a = 2;\n");
        repo.commit("edit a");
        assert_eq!(repo.pending_source(), PendingSource::GitFastPath);
        assert_eq!(
            git_tracks(&repo.root.join("src"), "a.ts"),
            GitTracking::Tracked
        );
    });
    let text = fs::read_to_string(&log).expect("the wrapper logged calls");
    let calls = text
        .lines()
        .map(|line| {
            let mut parts = line.split('\u{1e}');
            let argv = parts
                .next()
                .unwrap()
                .split('\u{1f}')
                .skip(1)
                .map(str::to_string)
                .collect::<Vec<_>>();
            (argv, parts.map(str::to_string).collect::<Vec<_>>())
        })
        .collect::<Vec<_>>();
    assert!(!calls.is_empty());
    for (argv, env) in &calls {
        assert_eq!(
            argv.get(..3),
            Some(&["-c", "core.fsmonitor=", "--no-optional-locks"].map(String::from)[..]),
            "{argv:?}"
        );
        assert_eq!(
            env,
            &["lazy=1", "prompt=0", "stdin=/dev/null"].map(String::from),
            "{argv:?}"
        );
    }
    let diffs = calls
        .iter()
        .filter(|(argv, _)| argv.iter().any(|arg| arg == "diff"))
        .collect::<Vec<_>>();
    assert!(!diffs.is_empty(), "the fast path ran a diff");
    for (argv, _) in diffs {
        assert!(
            argv.iter().any(|arg| arg == "--no-ext-diff")
                && argv.iter().any(|arg| arg == "--no-textconv"),
            "{argv:?}"
        );
    }
    for command in ["status", "--error-unmatch"] {
        assert!(
            calls
                .iter()
                .any(|(argv, _)| argv.iter().any(|arg| arg == command)),
            "no {command} call went through the wrapper: {calls:?}"
        );
    }
}
