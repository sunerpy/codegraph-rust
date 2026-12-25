//! The git fast path for pending status (upstream #1829 / #1878).
//!
//! Every case compares the reported changes with the full inventory, the
//! reference answer. Cases git can see must take the fast path; cases it might
//! not see must decline to the full inventory.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use codegraph_core::IndexPaths;
use codegraph_store::Store;
use codegraph_watch::git_pending_hooks;
use codegraph_watch::{
    GIT_PENDING_KEY, PendingChanges, PendingSource, pending_full_inventory,
    pending_project_changes_detailed, sync_changed_paths, sync_project_once,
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

/// The writer hooks are process-global: tests that set them, or that depend on
/// them being unset, run one at a time.
static HOOKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What a test holds while it runs: [`HOOKS`], and an empty
/// `XDG_CONFIG_HOME` of its own, so no global git attributes or config leak
/// in. The folder is removed when the test ends, before the lock is released.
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
        "cg_git_pending_xdg_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // Owned before anything can fail, so a failure still removes it.
    let isolated = Isolated {
        home,
        _hooks: hooks,
    };
    fs::create_dir_all(&isolated.home).unwrap();
    // SAFETY: every test here holds `HOOKS`, so none runs alongside.
    unsafe {
        // A system attributes file (Git for Windows ships one) or a global
        // one would make every case decline; the decline tests add their own.
        std::env::set_var("GIT_ATTR_NOSYSTEM", "1");
        std::env::set_var("XDG_CONFIG_HOME", &isolated.home);
    }
    isolated
}

fn codegraph_dir() -> Option<String> {
    std::env::var("CODEGRAPH_DIR").ok()
}

/// Sets `CODEGRAPH_DIR` for one test (every test here holds [`hooks_guard`],
/// so none runs alongside) and restores it on drop.
struct IndexDirGuard(Option<std::ffi::OsString>);

impl IndexDirGuard {
    fn set(name: &str) -> Self {
        let previous = std::env::var_os("CODEGRAPH_DIR");
        // SAFETY: tests in this binary are serialized by `hooks_guard`.
        unsafe { std::env::set_var("CODEGRAPH_DIR", name) };
        Self(previous)
    }
}

impl Drop for IndexDirGuard {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match self.0.take() {
                Some(value) => std::env::set_var("CODEGRAPH_DIR", value),
                None => std::env::remove_var("CODEGRAPH_DIR"),
            }
        }
    }
}

/// The record straight from the database file, readable even when an
/// interrupted writer left the namespace unreadable through the state gate.
fn raw_record(root: &Path) -> Option<serde_json::Value> {
    let db = IndexPaths::resolve(root, codegraph_dir().as_deref())
        .unwrap()
        .current_db();
    let conn =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    conn.query_row(
        "SELECT value FROM project_metadata WHERE key = ?1",
        [GIT_PENDING_KEY],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .map(|value| serde_json::from_str(&value).unwrap())
}

/// A path git accepts as a clone source on every platform: no Windows
/// verbatim prefix, forward slashes.
fn git_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    text.strip_prefix("//?/")
        .map_or(text.clone(), str::to_string)
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Run git in `dir` as a test repository's author, without the ambient
/// repository selection; its stdout. Panics when git fails.
fn git_in(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command.current_dir(dir);
    for var in GIT_ENV {
        command.env_remove(var);
    }
    let output = command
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

struct Repo {
    /// The project root (a subdirectory of the work tree for `in_subdir`).
    root: PathBuf,
    top: PathBuf,
}

impl Repo {
    fn new(tag: &str) -> Self {
        Self::with_project(tag, None)
    }

    fn in_subdir(tag: &str) -> Self {
        Self::with_project(tag, Some("packages/app"))
    }

    fn with_project(tag: &str, project: Option<&str>) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let top = std::env::temp_dir().join(format!(
            "cg_git_pending_{tag}_{}_{nanos}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&top).unwrap();
        let top = top.canonicalize().unwrap();
        let root = match project {
            Some(sub) => top.join(sub),
            None => top.clone(),
        };
        fs::create_dir_all(&root).unwrap();
        let repo = Self { root, top };
        repo.git_at(&repo.top, &["init", "-q", "."]);
        // Keep the index itself out of every commit, as a project does.
        fs::write(repo.top.join(".git/info/exclude"), ".codegraph/\n").unwrap();
        // The same byte- and case-exact git on every runner (Windows defaults
        // to `core.autocrlf=true`, macOS and Windows to `core.ignorecase`);
        // the decline tests set them back on purpose.
        for (key, value) in [
            ("core.autocrlf", "false"),
            ("core.ignorecase", "false"),
            ("core.precomposeunicode", "false"),
        ] {
            repo.git_at(&repo.top, &["config", key, value]);
        }
        repo
    }

    fn git_at(&self, dir: &Path, args: &[&str]) -> String {
        git_in(dir, args)
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_at(&self.top, args)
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

    /// A full sync; on a fresh project it builds the index.
    fn sync(&self) {
        sync_project_once(&self.root).expect("full sync");
    }

    fn sync_paths(&self, paths: &[&str]) {
        let db = IndexPaths::resolve(&self.root, codegraph_dir().as_deref())
            .unwrap()
            .current_db();
        sync_changed_paths(
            &self.root,
            db,
            paths.iter().map(|path| self.root.join(path)),
        )
        .expect("incremental sync");
    }

    fn store(&self) -> Store {
        let paths = IndexPaths::resolve(&self.root, codegraph_dir().as_deref()).unwrap();
        Store::open_for_read(&paths, Instant::now() + Duration::from_secs(30), || false)
            .expect("open the index")
    }

    fn pending(&self) -> (PendingChanges, PendingSource) {
        pending_project_changes_detailed(&self.root, &self.store()).expect("pending")
    }

    fn full(&self) -> PendingChanges {
        pending_full_inventory(&self.root, &self.store()).expect("full inventory")
    }

    fn record(&self) -> Option<serde_json::Value> {
        self.store()
            .get_project_metadata(GIT_PENDING_KEY)
            .unwrap()
            .map(|value| serde_json::from_str(&value).unwrap())
    }

    fn dirty(&self) -> BTreeSet<String> {
        self.record().expect("a git record")["dirty"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap().to_string())
            .collect()
    }

    /// The fast path answers, and agrees with the full inventory.
    fn assert_fast(&self, context: &str) -> PendingChanges {
        let (pending, source) = self.pending();
        assert_eq!(
            source,
            PendingSource::GitFastPath,
            "{context}: fast path taken"
        );
        assert_eq!(
            pending,
            self.full(),
            "{context}: fast path equals the inventory"
        );
        pending
    }

    /// The fast path declines, and the answer is the full inventory's.
    fn assert_declines(&self, context: &str) -> PendingChanges {
        let (pending, source) = self.pending();
        assert_eq!(source, PendingSource::FullInventory, "{context}: declined");
        assert_eq!(pending, self.full(), "{context}");
        pending
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.top);
    }
}

/// A project with two committed sources, indexed.
fn indexed(tag: &str) -> Option<Repo> {
    if !git_available() {
        return None;
    }
    let repo = Repo::new(tag);
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.write("src/b.ts", "export const b = 1;\n");
    repo.commit("init");
    repo.sync();
    Some(repo)
}

fn paths(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[test]
fn clean_edits_and_commits_take_the_fast_path() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("edits") else { return };
    assert!(repo.assert_fast("clean").is_empty());

    repo.write("src/a.ts", "export const a = 2;\n");
    assert_eq!(repo.assert_fast("an edit").modified, paths(&["src/a.ts"]));

    // #1829: committing the edit must not make it read as indexed.
    repo.commit("edit a");
    assert_eq!(
        repo.assert_fast("an edit, committed").modified,
        paths(&["src/a.ts"])
    );

    repo.write("src/c.ts", "export const c = 1;\n");
    repo.commit("add c");
    assert_eq!(
        repo.assert_fast("a new file, committed").added,
        paths(&["src/c.ts"])
    );

    fs::remove_file(repo.root.join("src/b.ts")).unwrap();
    assert_eq!(
        repo.assert_fast("a tracked delete").removed,
        paths(&["src/b.ts"])
    );
}

#[test]
fn a_commit_reverted_by_a_new_commit_reads_clean() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("revert") else {
        return;
    };
    repo.write("src/a.ts", "export const a = 2;\n");
    repo.commit("edit a");
    repo.git(&["revert", "--no-edit", "HEAD"]);
    assert!(repo.assert_fast("edit then revert").is_empty());
}

#[test]
fn a_file_indexed_dirty_then_restored_is_modified() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("restore") else {
        return;
    };
    repo.write("src/a.ts", "export const a = 99;\n");
    repo.sync(); // indexes the dirty content
    repo.git(&["checkout", "--", "."]);
    assert_eq!(repo.assert_fast("restored").modified, paths(&["src/a.ts"]));
}

#[test]
fn untracked_files_are_followed_through_add_edit_and_delete() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("untracked") else {
        return;
    };
    repo.write("src/u.ts", "export const u = 1;\n");
    assert_eq!(
        repo.assert_fast("untracked add").added,
        paths(&["src/u.ts"])
    );
    repo.sync();
    repo.write("src/u.ts", "export const u = 22;\n");
    assert_eq!(
        repo.assert_fast("untracked edit").modified,
        paths(&["src/u.ts"])
    );
    fs::remove_file(repo.root.join("src/u.ts")).unwrap();
    assert_eq!(
        repo.assert_fast("untracked delete").removed,
        paths(&["src/u.ts"])
    );
}

#[test]
fn an_amended_stamp_that_still_exists_keeps_the_fast_path() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("amend") else { return };
    repo.write("src/a.ts", "export const a = 3;\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "--amend", "--no-edit"]);
    assert_eq!(repo.assert_fast("amended").modified, paths(&["src/a.ts"]));
}

#[test]
fn an_incremental_sync_then_a_commit_reads_clean() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("incremental") else {
        return;
    };
    repo.write("src/a.ts", "export const a = 4;\n");
    repo.sync_paths(&["src/a.ts"]);
    assert!(
        repo.dirty().contains("src/a.ts"),
        "the requested path is recorded"
    );
    repo.commit("edit a");
    assert!(repo.assert_fast("incremental then commit").is_empty());
}

/// The scan keeps `.cache` although the watcher does not watch it.
#[test]
fn a_file_the_watcher_skips_but_the_scan_keeps_is_classified_by_the_scan() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let repo = Repo::new("cache");
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.write(".cache/c.ts", "export const c = 1;\n");
    repo.commit("init");
    repo.sync();
    repo.write(".cache/c.ts", "export const c = 2;\n");
    assert_eq!(
        repo.assert_fast(".cache edit").modified,
        paths(&[".cache/c.ts"])
    );
}

#[test]
fn a_project_below_its_work_tree_root_rebases_git_paths() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let repo = Repo::in_subdir("subdir");
    repo.write("src/a.ts", "export const a = 1;\n");
    fs::write(repo.top.join("outside.ts"), "export const o = 1;\n").unwrap();
    repo.commit("init");
    repo.sync();
    assert!(repo.assert_fast("subdir clean").is_empty());
    repo.write("src/a.ts", "export const a = 2;\n");
    repo.commit("edit");
    assert_eq!(
        repo.assert_fast("subdir commit").modified,
        paths(&["src/a.ts"])
    );
    repo.sync_paths(&["src/a.ts"]);
    assert!(
        repo.dirty().contains("src/a.ts"),
        "dirty is project-relative"
    );
    assert!(repo.assert_fast("subdir after incremental").is_empty());

    // An ignored file the scan keeps is invisible to git status: decline.
    fs::write(repo.root.join("src/.gitignore"), "local.ts\n").unwrap();
    repo.write("src/local.ts", "export const l = 1;\n");
    repo.assert_declines("subdir nested .gitignore");
}

#[test]
fn no_git_an_empty_repo_or_no_record_declines() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let plain = std::env::temp_dir().join(format!("cg_git_pending_plain_{}", std::process::id()));
    let _ = fs::remove_dir_all(&plain);
    fs::create_dir_all(plain.join("src")).unwrap();
    fs::write(plain.join("src/a.ts"), "export const a = 1;\n").unwrap();
    sync_project_once(&plain).unwrap();
    let paths = IndexPaths::resolve(&plain, None).unwrap();
    let store =
        Store::open_for_read(&paths, Instant::now() + Duration::from_secs(30), || false).unwrap();
    let (_, source) = pending_project_changes_detailed(&plain, &store).unwrap();
    assert_eq!(source, PendingSource::FullInventory, "not a git work tree");
    drop(store);
    fs::remove_dir_all(&plain).ok();

    let empty = Repo::new("empty");
    empty.write("src/a.ts", "export const a = 1;\n");
    empty.sync();
    empty.assert_declines("a repository without a commit");

    let Some(repo) = indexed("no-record") else {
        return;
    };
    let db = IndexPaths::resolve(&repo.root, codegraph_dir().as_deref())
        .unwrap()
        .current_db();
    rusqlite::Connection::open(db)
        .unwrap()
        .execute(
            "DELETE FROM project_metadata WHERE key = ?1",
            [GIT_PENDING_KEY],
        )
        .unwrap();
    repo.assert_declines("an index from before the record existed");
}

#[test]
fn an_unknown_stamp_or_a_new_scope_declines() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("stamp") else { return };
    // Rebuild on a commit, then make that commit vanish entirely.
    repo.write("src/a.ts", "export const a = 5;\n");
    repo.commit("doomed");
    repo.sync();
    repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
    repo.git(&["reflog", "expire", "--expire=now", "--all"]);
    repo.git(&["gc", "-q", "--prune=now"]);
    repo.assert_declines("the stamp is gone");

    let Some(repo) = indexed("scope") else { return };
    fs::write(repo.root.join(".gitignore"), "src/b.ts\n").unwrap();
    repo.assert_declines("the root .gitignore changed");
}

/// `.git/info/exclude` decides scan membership (upstream #1728) but hides
/// nothing from `git status` that is already tracked, so a record made before
/// an edit to it proves nothing afterwards.
#[test]
fn a_changed_repository_exclude_declines() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("exclude-scope") else {
        return;
    };
    fs::write(
        repo.top.join(".git/info/exclude"),
        ".codegraph/\nsrc/b.ts\n",
    )
    .unwrap();
    let pending = repo.assert_declines("the repository exclude file changed");
    assert_eq!(pending.removed, paths(&["src/b.ts"]));
}

#[test]
fn nested_repositories_submodules_and_hidden_changes_decline() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("nested") else {
        return;
    };
    let nested = repo.root.join("vendored");
    fs::create_dir_all(&nested).unwrap();
    repo.git_at(&nested, &["init", "-q", "."]);
    fs::write(nested.join("v.ts"), "export const v = 1;\n").unwrap();
    repo.assert_declines("an untracked nested repository");

    let Some(repo) = indexed("assume") else {
        return;
    };
    repo.git(&["update-index", "--assume-unchanged", "src/a.ts"]);
    repo.write("src/a.ts", "export const a = 6;\n");
    assert_eq!(
        repo.assert_declines("assume-unchanged").modified,
        paths(&["src/a.ts"])
    );

    if !git_available() {
        return;
    }
    let source = Repo::new("submodule-source");
    source.write("lib.ts", "export const lib = 1;\n");
    source.commit("lib");
    let host = Repo::new("submodule-host");
    host.write("src/a.ts", "export const a = 1;\n");
    host.git(&["submodule", "add", "-q", &git_path(&source.top), "sub"]);
    host.git(&["config", "-f", ".gitmodules", "submodule.sub.ignore", "all"]);
    host.commit("submodule");
    host.sync();
    fs::write(host.root.join("sub/lib.ts"), "export const lib = 2;\n").unwrap();
    assert_eq!(
        host.assert_declines("a submodule with ignore = all")
            .modified,
        paths(&["sub/lib.ts"])
    );
}

#[test]
fn an_ignored_file_the_scan_includes_declines() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let repo = Repo::new("include");
    repo.write(".gitignore", "gen/\n");
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.write("gen/keep.ts", "export const k = 1;\n");
    repo.commit("init");
    repo.sync();
    // Configure the include once the index exists, then let a full sync take it.
    repo.write(
        ".codegraph/config.toml",
        "[app]\nname = \"cg\"\n\n[indexing]\ninclude = [\"gen/keep.ts\"]\n",
    );
    repo.sync();
    repo.write("gen/keep.ts", "export const k = 2;\n");
    assert_eq!(
        repo.assert_declines("git ignores a file the scan includes")
            .modified,
        paths(&["gen/keep.ts"])
    );
}

#[test]
fn symlinks_decline() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("links") else { return };
    let outside = repo.top.with_extension("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("o.ts"), "export const o = 1;\n").unwrap();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&outside, repo.root.join("linked"));
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(&outside, repo.root.join("linked"));
    match made {
        Ok(()) => {}
        Err(error) if std::env::var_os("CI").is_some() => {
            panic!("CI must be able to create symlinks: {error}")
        }
        Err(_) => return,
    }
    repo.assert_declines("a new symlink to a directory");
    repo.sync();
    assert_eq!(repo.record().unwrap()["links"], serde_json::json!(true));
    repo.assert_declines("an index built through a symlink");
    fs::remove_dir_all(&outside).ok();
}

/// Start a just-written executable once, retrying while the kernel reports it busy, then stop it.
///
/// Another thread of this test binary may fork while the file is still open for writing; the
/// child holds the inherited descriptor until it execs, and running the file meanwhile fails with
/// ETXTBSY. Here that failure looked like a declined git, so the test passed without the timeout
/// ever running. Once one start succeeds no writer is left.
#[cfg(unix)]
fn wait_until_executable(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match std::process::Command::new(path)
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

#[cfg(unix)]
#[test]
fn a_hanging_git_declines_within_the_timeout() {
    use std::os::unix::fs::PermissionsExt as _;

    let _hooks = hooks_guard();
    let Some(repo) = indexed("timeout") else {
        return;
    };
    let fake = repo.top.with_extension("fake-git");
    // `exec`, so killing the stand-in kills the sleep too and leaves no orphan behind.
    fs::write(&fake, "#!/bin/sh\nexec sleep 30\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    wait_until_executable(&fake);
    git_pending_hooks::set_git_program(Some(fake.clone()));
    git_pending_hooks::set_git_timeout(Some(Duration::from_millis(300)));
    let started = Instant::now();
    let declined = repo.pending();
    git_pending_hooks::set_git_program(None);
    git_pending_hooks::set_git_timeout(None);
    assert_eq!(declined.1, PendingSource::FullInventory);
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "the stand-in git ran until the timeout, rather than failing to start"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the timeout bounds the wait"
    );
    fs::remove_file(&fake).ok();
}

#[test]
fn a_full_build_and_a_full_sync_write_the_record() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("writers") else {
        return;
    };
    let first = repo.record().expect("a full build writes the record");
    let head = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(first["commit"], serde_json::json!(head));
    repo.write("src/a.ts", "export const a = 7;\n");
    repo.commit("next");
    repo.sync();
    let second = repo.record().expect("a full sync replaces the record");
    let head = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(second["commit"], serde_json::json!(head));
}

/// A file read in a transient state and restored before the record is written
/// still reaches `dirty` (its stat moved).
#[test]
fn a_file_changed_and_restored_during_the_build_stays_dirty() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let repo = Repo::new("race-read");
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.commit("init");
    let file = repo.root.join("src/a.ts");
    let original = fs::read(&file).unwrap();
    let mutate = file.clone();
    git_pending_hooks::set_after_git_begin(Some(Box::new(move |_| {
        fs::write(&mutate, "export const a = 123;\n").unwrap();
    })));
    let restore = file.clone();
    git_pending_hooks::set_before_git_record(Some(Box::new(move |_| {
        fs::write(&restore, &original).unwrap();
        let later = SystemTime::now() + Duration::from_secs(2);
        fs::File::options()
            .write(true)
            .open(&restore)
            .unwrap()
            .set_modified(later)
            .unwrap();
    })));
    repo.sync();
    git_pending_hooks::set_after_git_begin(None);
    git_pending_hooks::set_before_git_record(None);
    assert!(repo.dirty().contains("src/a.ts"), "{:?}", repo.dirty());
    assert_eq!(
        repo.assert_fast("restored after read").modified,
        paths(&["src/a.ts"])
    );
}

/// A file the scan never saw — briefly gone, or briefly excluded — reaches
/// `dirty` through the fresh-scan comparison.
#[test]
fn a_file_missing_from_the_scan_and_then_restored_stays_dirty() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    for exclude in [false, true] {
        let repo = Repo::new(if exclude { "race-ignore" } else { "race-gone" });
        repo.write("src/a.ts", "export const a = 1;\n");
        repo.write("src/z.ts", "export const z = 1;\n");
        repo.commit("init");
        let root = repo.root.clone();
        git_pending_hooks::set_after_git_begin(Some(Box::new(move |_| {
            if exclude {
                fs::write(root.join(".gitignore"), "src/z.ts\n").unwrap();
            } else {
                fs::rename(root.join("src/z.ts"), root.join("z.ts.away")).unwrap();
            }
        })));
        let root = repo.root.clone();
        git_pending_hooks::set_before_git_record(Some(Box::new(move |_| {
            if exclude {
                fs::remove_file(root.join(".gitignore")).unwrap();
            } else {
                fs::rename(root.join("z.ts.away"), root.join("src/z.ts")).unwrap();
            }
        })));
        repo.sync();
        git_pending_hooks::set_after_git_begin(None);
        git_pending_hooks::set_before_git_record(None);
        assert!(
            repo.dirty().contains("src/z.ts"),
            "{exclude}: {:?}",
            repo.dirty()
        );
        assert_eq!(
            repo.assert_fast("omitted then restored").added,
            paths(&["src/z.ts"]),
            "exclude={exclude}"
        );
    }
}

/// A full sync forgets the record before any row moves, so an interrupted
/// one can never leave a stale record behind.
#[test]
fn a_full_sync_forgets_the_record_before_it_scans() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("forget") else {
        return;
    };
    assert!(repo.record().is_some());
    let db = IndexPaths::resolve(&repo.root, codegraph_dir().as_deref())
        .unwrap()
        .current_db();
    let absent = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&absent);
    git_pending_hooks::set_after_git_begin(Some(Box::new(move |_| {
        let conn =
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let present: Option<String> = conn
            .query_row(
                "SELECT value FROM project_metadata WHERE key = ?1",
                [GIT_PENDING_KEY],
                |row| row.get(0),
            )
            .ok();
        seen.store(present.is_none(), Ordering::SeqCst);
    })));
    repo.sync();
    git_pending_hooks::set_after_git_begin(None);
    assert!(
        absent.load(Ordering::SeqCst),
        "the record was gone during the sync"
    );
    assert!(repo.record().is_some(), "and written again at its end");
}

/// `CODEGRAPH_DIR` names a single project-local index root. The watcher's
/// policy only knows `.codegraph*`, but the scan prunes the exact root, so
/// the index's own files never become candidates.
#[test]
fn a_custom_index_root_is_excluded_by_the_scan_rules() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let _dir = IndexDirGuard::set("cgidx");
    let repo = Repo::new("custom-root");
    fs::write(repo.top.join(".git/info/exclude"), "").unwrap();
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.commit("init");
    repo.sync();
    assert!(
        repo.root.join("cgidx").is_dir(),
        "the index lives in the custom root"
    );
    assert!(repo.assert_fast("custom root, clean").is_empty());
    repo.write("src/a.ts", "export const a = 2;\n");
    assert_eq!(
        repo.assert_fast("custom root, an edit").modified,
        paths(&["src/a.ts"])
    );
}

#[test]
fn a_submodule_below_a_subdirectory_project_declines() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let source = Repo::new("subdir-submodule-source");
    source.write("lib.ts", "export const lib = 1;\n");
    source.commit("lib");
    let repo = Repo::in_subdir("subdir-submodule");
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.commit("init");
    repo.git(&[
        "submodule",
        "add",
        "-q",
        &git_path(&source.top),
        "packages/app/vendor",
    ]);
    repo.commit("submodule");
    repo.sync();
    assert_eq!(
        repo.record().expect("a record")["submodules"],
        serde_json::json!(true),
        "the --full-name gitlink check sees a submodule below the project"
    );
    repo.assert_declines("a submodule below a subdirectory project");
}

/// A full sync that dies after forgetting the record and before writing the
/// new one leaves no record, never a stale one.
#[test]
fn an_interrupted_full_sync_leaves_no_record() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("interrupted-full") else {
        return;
    };
    assert!(raw_record(&repo.root).is_some());
    repo.write("src/a.ts", "export const a = 8;\n");
    git_pending_hooks::set_before_git_record(Some(Box::new(|_| {
        panic!("injected failure before the record is written")
    })));
    let root = repo.root.clone();
    let outcome =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sync_project_once(&root)));
    git_pending_hooks::set_before_git_record(None);
    assert!(
        outcome.is_err(),
        "the injected failure interrupted the sync"
    );
    assert!(raw_record(&repo.root).is_none(), "no stale record survives");
}

/// An incremental sync records its paths before any row moves, so one that
/// dies right after still leaves them in `dirty`.
#[test]
fn an_interrupted_incremental_sync_keeps_its_paths_recorded() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("interrupted-incremental") else {
        return;
    };
    repo.write("src/a.ts", "export const a = 9;\n");
    git_pending_hooks::set_after_incremental_extend(Some(Box::new(|_| {
        panic!("injected failure before any row moves")
    })));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        repo.sync_paths(&["src/a.ts"])
    }));
    git_pending_hooks::set_after_incremental_extend(None);
    assert!(
        outcome.is_err(),
        "the injected failure interrupted the sync"
    );
    let record = raw_record(&repo.root).expect("the record survives");
    assert!(
        record["dirty"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path == "src/a.ts"),
        "{record}"
    );
}

/// Git compares content after line-ending conversion, so a revert can rewrite
/// a file's bytes (LF to CRLF) while `git status` calls it clean. The fast path
/// must decline, and the full inventory reports the changed bytes.
#[test]
fn line_ending_conversion_declines() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("autocrlf") else {
        return;
    };
    repo.git(&["config", "core.autocrlf", "true"]);
    repo.write("src/a.ts", "export const a = 2;\n");
    repo.commit("edit a");
    repo.git(&["revert", "--no-edit", "HEAD"]);
    repo.assert_declines("core.autocrlf");
}

#[test]
fn gitattributes_and_case_insensitive_names_decline() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("attributes") else {
        return;
    };
    repo.write(".gitattributes", "* text=auto\n");
    repo.assert_declines("a .gitattributes file");

    let Some(repo) = indexed("ignorecase") else {
        return;
    };
    repo.git(&["config", "core.ignorecase", "true"]);
    repo.assert_declines("core.ignorecase");
}

/// A global attributes file (the XDG default, as `git var GIT_ATTR_GLOBAL`
/// resolves it) converts content as much as a `.gitattributes` does.
#[test]
fn a_global_attributes_file_declines() {
    let isolated = hooks_guard();
    let Some(repo) = indexed("global-attributes") else {
        return;
    };
    assert!(repo.assert_fast("no attributes anywhere").is_empty());
    let attributes = isolated.home.join("git").join("attributes");
    fs::create_dir_all(attributes.parent().unwrap()).unwrap();
    fs::write(&attributes, "* text=auto\n").unwrap();
    let declined = repo.pending().1;
    fs::remove_file(&attributes).unwrap();
    assert_eq!(declined, PendingSource::FullInventory);
}

/// Only the value git uses counts: a global `core.autocrlf=true` that the
/// repository overrides with `false` converts nothing (Git for Windows ships
/// `true` in its system config).
#[test]
fn an_overridden_conversion_setting_keeps_the_fast_path() {
    let isolated = hooks_guard();
    let Some(repo) = indexed("overridden") else {
        return;
    };
    let global = isolated.home.join("gitconfig-autocrlf");
    fs::write(&global, "[core]\n\tautocrlf = true\n\tignorecase = true\n").unwrap();
    let previous = std::env::var_os("GIT_CONFIG_GLOBAL");
    // SAFETY: tests in this binary are serialized by `hooks_guard`.
    unsafe { std::env::set_var("GIT_CONFIG_GLOBAL", &global) };
    let (pending, source) = repo.pending();
    // SAFETY: as above.
    unsafe {
        match previous {
            Some(value) => std::env::set_var("GIT_CONFIG_GLOBAL", value),
            None => std::env::remove_var("GIT_CONFIG_GLOBAL"),
        }
    }
    fs::remove_file(&global).ok();
    assert_eq!(source, PendingSource::GitFastPath, "the local false wins");
    assert!(pending.is_empty());
}

/// A `.gitattributes` above a project rooted below its work tree still
/// applies to the project's files.
#[test]
fn an_ancestor_gitattributes_above_a_subdirectory_project_declines() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let repo = Repo::in_subdir("ancestor-attributes");
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.commit("init");
    repo.sync();
    assert!(repo.assert_fast("no attributes yet").is_empty());
    for (dir, label) in [
        (repo.top.clone(), "the work-tree root"),
        (repo.top.join("packages"), "an intermediate directory"),
    ] {
        let attributes = dir.join(".gitattributes");
        fs::write(&attributes, "* text=auto\n").unwrap();
        repo.assert_declines(label);
        fs::remove_file(&attributes).unwrap();
    }
    assert!(repo.assert_fast("attributes removed again").is_empty());
}

/// A tracked folder whose name is not UTF-8 holds an ignored `.gitattributes`
/// that marks a clean filter: git reads it for the folder's files, but a name
/// read as UTF-8 with replacement characters points elsewhere. Neither a full
/// build's capture nor the fast path runs `git status`, which would run the
/// filter; the full inventory answers.
#[cfg(unix)]
#[test]
fn an_ignored_attributes_file_in_a_folder_named_in_no_utf8_declines() {
    use std::os::unix::ffi::OsStrExt as _;

    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::new("no-utf8-folder");
    let folder = repo.root.join(std::ffi::OsStr::from_bytes(b"d\xff"));
    if let Err(error) = fs::create_dir(&folder) {
        eprintln!("skipped: this file system takes no name that is not UTF-8 ({error})");
        return;
    }
    fs::write(folder.join("x.ts"), "export const x = 1;\n").unwrap();
    repo.write(".gitignore", "d*/.gitattributes\n");
    repo.commit("init");
    repo.sync();
    fs::write(folder.join(".gitattributes"), "* filter=evil\n").unwrap();
    let marker = repo.top.with_extension("marker");
    let clean = format!("echo hit >> '{}'; cat", git_path(&marker));
    repo.git(&["config", "filter.evil.clean", &clean]);
    fs::OpenOptions::new()
        .write(true)
        .open(folder.join("x.ts"))
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(86_400))
        .unwrap();
    let mut control = Command::new("git");
    control.current_dir(&repo.top);
    for var in GIT_ENV {
        control.env_remove(var);
    }
    let _ = control
        .args(["--no-optional-locks", "status", "--porcelain"])
        .output();
    let ran = marker.exists();
    let _ = fs::remove_file(&marker);
    if !ran {
        skip("plain `git status` did not run the clean filter");
        return;
    }

    let capture = codegraph_watch::GitIndexCapture::begin(
        &repo.root,
        &codegraph_extract::ExtractOptions::default(),
    );
    let captured_hit = marker.exists();
    let (pending, source) = repo.pending();
    let hit = marker.exists();
    let _ = fs::remove_file(&marker);
    assert!(
        !captured_hit,
        "the capture of a full build ran the clean filter"
    );
    assert!(!hit, "the fast path ran the clean filter");
    assert!(
        capture.is_none(),
        "the folder's attributes may convert content"
    );
    assert_eq!(source, PendingSource::FullInventory, "declined");
    assert_eq!(pending, repo.full());
}

/// W4-LIQ-01: a Shopify theme marker among git's candidates declines, since
/// its coming or going makes the theme's unchanged JSON templates source or
/// not, which git never reports; an edit of other JSON stays fast.
#[test]
fn a_shopify_theme_marker_declines() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let repo = Repo::new("shopify");
    repo.write("sections/main.liquid", "<main></main>\n");
    repo.write(
        "templates/index.json",
        "{\"sections\":{\"main\":{\"type\":\"main\"}},\"order\":[\"main\"]}",
    );
    repo.write("config/settings_data.json", "{}");
    repo.commit("init");
    repo.sync();
    assert!(repo.assert_fast("no theme").is_empty());

    repo.write("config/settings_data.json", "{\"current\":{}}");
    assert!(repo.assert_fast("JSON that marks no theme").is_empty());

    repo.write("config/settings_schema.json", "[]");
    assert_eq!(
        repo.assert_declines("an added settings schema").added,
        paths(&["templates/index.json"])
    );
    // Once synced and committed, the marker is no candidate.
    repo.commit("mark the theme");
    repo.sync();
    assert!(repo.assert_fast("the marker, committed").is_empty());

    fs::remove_file(repo.root.join("config/settings_schema.json")).unwrap();
    assert_eq!(
        repo.assert_declines("a removed settings schema").removed,
        paths(&["templates/index.json"])
    );
}

/// OD-B17: the default `ignore_dirs` skips `addons` only beside a
/// `project.godot`, so a `project.godot` among git's candidates declines:
/// its coming or going moves the unchanged files of the `addons/` beside it
/// in or out of scope, which git never reports. An edit of the file once
/// committed stays a candidate that declines; other edits stay fast.
#[test]
fn a_godot_project_file_declines() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let repo = Repo::new("godot");
    repo.write("src/app.ts", "export const app = 1;\n");
    repo.write("addons/helper.ts", "export const helper = 1;\n");
    repo.commit("init");
    repo.sync();
    assert!(repo.assert_fast("no Godot project").is_empty());

    repo.write("src/app.ts", "export const app = 2;\n");
    assert_eq!(
        repo.assert_fast("an edit beside no project.godot").modified,
        paths(&["src/app.ts"])
    );
    repo.commit("edit");
    repo.sync();

    repo.write("project.godot", "config_version=5\n");
    assert_eq!(
        repo.assert_declines("an added project.godot").removed,
        paths(&["addons/helper.ts"])
    );
    repo.commit("make it a Godot project");
    repo.sync();
    assert!(repo.assert_fast("the project file, committed").is_empty());

    fs::remove_file(repo.root.join("project.godot")).unwrap();
    assert_eq!(
        repo.assert_declines("a removed project.godot").added,
        paths(&["addons/helper.ts"])
    );
}

/// Writes into the folder `dir` the `.git` file `git worktree add` leaves in
/// a linked worktree, naming one of this repository's worktrees. Git never
/// lists a path named `.git`, so this is no candidate.
fn write_worktree_pointer(repo: &Repo, dir: &str) {
    let name = dir.rsplit('/').next().unwrap();
    repo.write(
        &format!("{dir}/.git"),
        &format!("gitdir: {}/.git/worktrees/{name}\n", git_path(&repo.top)),
    );
}

/// A committed project whose folder `dir` holds a tracked source, beside
/// `src/a.ts`.
fn with_a_tracked_folder(tag: &str, dir: &str) -> Repo {
    let repo = Repo::new(tag);
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.write(&format!("{dir}/src/w.ts"), "export const w = 1;\n");
    repo.commit("init");
    repo
}

/// The answer must be the full inventory's, `expected` of `kind`, with the
/// fast path declined: git lists no candidate for the change.
fn assert_declines_with(repo: &Repo, kind: &str, expected: &[&str], context: &str) {
    let (pending, source) = repo.pending();
    let reported = match kind {
        "added" => pending.added.clone(),
        "removed" => pending.removed.clone(),
        _ => unreachable!("a kind of change: {kind}"),
    };
    assert_eq!(reported, paths(expected), "{context}: {kind}");
    assert_eq!(pending, repo.full(), "{context}: the inventory agrees");
    assert_eq!(source, PendingSource::FullInventory, "{context}: declined");
}

/// A `.git` file naming a linked worktree, written into a folder whose files
/// the repository tracks: the scan leaves the folder out from then on, so its
/// files read as removed, though git lists no candidate there (no path named
/// `.git`, and the files are unchanged). The fast path declines; a full sync
/// drops the files, and the fast path answers again with the pointer in
/// place. At the root and deeper.
#[test]
fn a_worktree_pointer_written_into_a_tracked_folder_reads_its_files_as_removed() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    for dir in ["wt", "packages/tools/wt"] {
        let repo = with_a_tracked_folder(&format!("pointer-in-{}", dir.replace('/', "-")), dir);
        repo.sync();
        assert!(
            repo.assert_fast(&format!("{dir}/ is no worktree"))
                .is_empty()
        );

        write_worktree_pointer(&repo, dir);
        let context = format!("a worktree pointer written into {dir}/");
        assert_declines_with(&repo, "removed", &[&format!("{dir}/src/w.ts")], &context);
        assert_sync_matches_a_fresh_index(&repo, &context);
        assert!(repo.assert_fast(&format!("{context}, synced")).is_empty());
    }
}

/// The other way: a tracked folder the scan left out as a linked worktree
/// loses its `.git` pointer, or has it rewritten to name a submodule's git
/// directory, which is no worktree. Its files come back into scope unchanged,
/// again with no candidate. The fast path declines until a full sync.
#[test]
fn a_worktree_pointer_taken_from_a_tracked_folder_reads_its_files_as_added() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    for undo in ["removed", "rewritten"] {
        let repo = with_a_tracked_folder(&format!("pointer-{undo}"), "wt");
        write_worktree_pointer(&repo, "wt");
        repo.sync();
        assert!(
            repo.assert_fast("a tracked folder the scan leaves out")
                .is_empty()
        );

        let pointer = repo.root.join("wt/.git");
        match undo {
            "removed" => fs::remove_file(&pointer).unwrap(),
            _ => fs::write(&pointer, "gitdir: ../.git/modules/wt\n").unwrap(),
        }
        let context = format!("the worktree pointer {undo}");
        assert_declines_with(&repo, "added", &["wt/src/w.ts"], &context);
        assert_sync_matches_a_fresh_index(&repo, &context);
        assert!(repo.assert_fast(&format!("{context}, synced")).is_empty());
    }
}

/// A linked worktree nested in the project, removed whole: nothing it held
/// comes back into scope, so once git stops listing the worktree the fast
/// path answers again, before any sync.
#[test]
fn a_nested_worktree_removed_whole_keeps_the_fast_path() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("nested-worktree-removed") else {
        skip("git is not installed");
        return;
    };
    let nested = repo.root.join("wt");
    repo.git(&["worktree", "add", "-q", "-b", "nested", &git_path(&nested)]);
    repo.sync();
    assert!(
        repo.assert_declines("git lists the nested worktree")
            .is_empty()
    );

    repo.git(&["worktree", "remove", "--force", &git_path(&nested)]);
    assert!(!nested.exists(), "the nested worktree is gone");
    assert!(repo.assert_fast("the nested worktree removed").is_empty());
}

/// A tracked folder made a linked worktree, with its new `.git` pointer
/// handed to an incremental sync, as the watcher does: the sync drops the
/// folder's files, while only a full sync records the folder the scan now
/// leaves out, so the record names the pointer alone, among its paths.
fn with_a_pointer_an_incremental_sync_took_in(tag: &str, dir: &str) -> Repo {
    let repo = with_a_tracked_folder(tag, dir);
    repo.sync();
    write_worktree_pointer(&repo, dir);
    let pointer = format!("{dir}/.git");
    repo.sync_paths(&[&pointer]);
    assert_eq!(
        repo.record().expect("a git record")["worktrees"],
        serde_json::json!([]),
        "{tag}: an incremental sync records no folder the scan leaves out"
    );
    assert!(
        repo.dirty().contains(&pointer),
        "{tag}: the record names the pointer"
    );
    let (pending, _) = repo.pending();
    assert!(pending.is_empty(), "{tag}: the folder's files are dropped");
    assert_eq!(pending, repo.full(), "{tag}: the inventory agrees");
    repo
}

/// That pointer, then taken away or rewritten to name a submodule's git
/// directory while no watcher runs: the folder's files come back unchanged,
/// and the record names neither the folder nor them, only the pointer, which
/// git never lists. A nested `.git` among the candidates declines. At the
/// root and deeper.
#[test]
fn a_worktree_pointer_an_incremental_sync_took_in_then_taken_away_reads_its_files_as_added() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    for dir in ["wt", "packages/tools/wt"] {
        for undo in ["removed", "rewritten"] {
            let tag = format!("pointer-synced-{undo}-{}", dir.replace('/', "-"));
            let repo = with_a_pointer_an_incremental_sync_took_in(&tag, dir);
            let pointer = repo.root.join(dir).join(".git");
            match undo {
                "removed" => fs::remove_file(&pointer).unwrap(),
                _ => fs::write(&pointer, "gitdir: ../.git/modules/wt\n").unwrap(),
            }
            let context = format!("{tag}: the worktree pointer {undo}");
            assert_declines_with(&repo, "added", &[&format!("{dir}/src/w.ts")], &context);
            assert_sync_matches_a_fresh_index(&repo, &context);
            assert!(repo.assert_fast(&format!("{context}, synced")).is_empty());
        }
    }
}

/// The record keeps the pointer among its paths until the next full sync, so
/// the fast path declines until then, though nothing is pending; that sync
/// records the folder instead, and the fast path answers again with the
/// pointer in place, its removal then declining through the recorded folder.
#[test]
fn a_worktree_pointer_an_incremental_sync_took_in_declines_until_a_full_sync() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = with_a_pointer_an_incremental_sync_took_in("pointer-synced-kept", "wt");
    assert!(
        repo.assert_declines("the record names the pointer")
            .is_empty()
    );

    repo.sync();
    assert_eq!(
        repo.record().expect("a git record")["worktrees"],
        serde_json::json!(["wt"]),
        "a full sync records the folder"
    );
    assert!(
        !repo.dirty().contains("wt/.git"),
        "a full sync drops the pointer from the record's paths"
    );
    assert!(repo.assert_fast("after a full sync").is_empty());

    fs::remove_file(repo.root.join("wt/.git")).unwrap();
    assert_declines_with(
        &repo,
        "added",
        &["wt/src/w.ts"],
        "the pointer removed after a full sync",
    );
}

/// A project that is itself a linked worktree holds its own `.git` pointer
/// at the root, which makes no folder of the project one: handed to an
/// incremental sync, it keeps the fast path.
#[test]
fn a_linked_worktree_projects_own_pointer_keeps_the_fast_path() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let main = Repo::new("own-pointer");
    main.write("src/a.ts", "export const a = 1;\n");
    main.commit("init");
    let path = main.top.with_extension("linked");
    main.git(&["worktree", "add", "-q", "-b", "linked", &git_path(&path)]);
    let top = path.canonicalize().unwrap();
    let linked = Repo {
        root: top.clone(),
        top,
    };
    assert!(
        linked.root.join(".git").is_file(),
        "the project's own pointer"
    );
    linked.sync();
    assert!(linked.assert_fast("a linked worktree project").is_empty());

    linked.sync_paths(&[".git"]);
    assert!(
        linked.dirty().contains(".git"),
        "the record names the project's own pointer"
    );
    assert!(
        linked
            .assert_fast("its own pointer among the record's paths")
            .is_empty()
    );
}

/// A record an older codegraph wrote (version 3) names no folder its scan
/// left out as a linked worktree, so it cannot tell one losing its pointer:
/// status takes the full inventory, and the next full sync writes a record
/// the fast path takes. A version 3 record that carries the list proves
/// nothing either.
#[test]
fn a_record_from_before_worktree_folders_were_recorded_declines_until_a_full_sync() {
    let _hooks = hooks_guard();
    for carries_the_list in [false, true] {
        let Some(repo) = indexed(&format!("record-v3-{carries_the_list}")) else {
            skip("git is not installed");
            return;
        };
        let mut record = raw_record(&repo.root).expect("a record");
        let fields = record.as_object_mut().unwrap();
        fields.insert("v".to_string(), serde_json::json!(3));
        fields.remove("worktrees");
        if carries_the_list {
            fields.insert("worktrees".to_string(), serde_json::json!([]));
        }
        write_raw_record(&repo.root, &record);

        let context = format!("a version 3 record, carrying the list: {carries_the_list}");
        assert!(repo.assert_declines(&context).is_empty());
        repo.sync();
        assert!(
            repo.assert_fast(&format!("{context}, after a full sync"))
                .is_empty()
        );
    }
}

/// W4-LIQ-01: a Shopify theme marker counts though git ignores it, so git
/// hiding one (an ignored marker, or an ignored `config/` beside a theme's
/// JSON folders) declines: `git status` never reports its coming or going,
/// nor a recorded theme losing it. An ignored `config/` with no JSON folder
/// beside it stays fast.
#[test]
fn a_git_ignored_shopify_theme_marker_declines() {
    let _hooks = hooks_guard();
    if !git_available() {
        return;
    }
    let template = "{\"sections\":{\"main\":{\"type\":\"main\"}},\"order\":[\"main\"]}";
    let repo = Repo::new("shopify-ignored");
    repo.write(".gitignore", "settings_schema.json\napp/config/\n");
    repo.write("sections/main.liquid", "<main></main>\n");
    repo.write("templates/index.json", template);
    // `app/` keeps a tracked file: git lists a wholly ignored directory as
    // ignored itself, which declines already (the scan descends into it).
    repo.write("app/config/local.yml", "a: 1\n");
    repo.write("app/main.ts", "export const app = 1;\n");
    repo.commit("init");
    repo.sync();
    assert!(
        repo.assert_fast("an ignored config/ with no JSON beside it")
            .is_empty()
    );

    repo.write("config/settings_schema.json", "[]");
    assert_eq!(
        repo.assert_declines("an ignored settings schema").added,
        paths(&["templates/index.json"])
    );
    repo.sync();
    assert!(
        repo.assert_declines("the ignored marker, synced")
            .is_empty()
    );
    // Gone, the ignored marker leaves nothing for git to list; the theme the
    // index records has lost its marker.
    fs::remove_file(repo.root.join("config/settings_schema.json")).unwrap();
    assert_eq!(
        repo.assert_declines("the ignored marker, removed").removed,
        paths(&["templates/index.json"])
    );

    let dir = Repo::new("shopify-ignored-dir");
    dir.write(".gitignore", "config/\n");
    dir.write("sections/main.liquid", "<main></main>\n");
    dir.write("templates/index.json", template);
    dir.commit("init");
    dir.sync();
    dir.write("config/settings_schema.json", "[]");
    assert_eq!(
        dir.assert_declines("a settings schema in an ignored config/")
            .added,
        paths(&["templates/index.json"])
    );
}

/// A committed name the index cannot store as it is (a backslash is an
/// ordinary byte of a name on Linux and macOS) is pending nowhere: the scan
/// skips it, so neither the fast path, which takes the name from git, nor the
/// full inventory reports it, before or after a sync, and no sync stores it.
#[cfg(unix)]
#[test]
fn a_committed_name_the_index_cannot_store_is_pending_nowhere() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("unstorable") else {
        return;
    };
    repo.write("..\\outside\\o.cs", "public class Decoy {}\n");
    repo.commit("a name holding backslashes");

    let (pending, source) = repo.pending();
    let full = repo.full();
    assert!(
        pending.is_empty() && full.is_empty(),
        "pending through {source:?}: {pending:?}; the full inventory: {full:?}"
    );
    repo.sync();
    let (pending, source) = repo.pending();
    let full = repo.full();
    assert!(
        pending.is_empty() && full.is_empty(),
        "after a sync, pending through {source:?}: {pending:?}; the full inventory: {full:?}"
    );
    let mut stored = repo
        .store()
        .all_files()
        .unwrap()
        .into_iter()
        .map(|file| file.path)
        .collect::<Vec<_>>();
    stored.sort();
    assert_eq!(stored, paths(&["src/a.ts", "src/b.ts"]));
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

/// Why this git cannot run the sparse-checkout cases, or `None` when it can:
/// `git sparse-checkout set` takes `--cone`, `--no-cone` and `--sparse-index`,
/// and `git ls-files` takes `--sparse`, from git 2.35.
fn sparse_checkout_unsupported() -> Option<String> {
    git_older_than(2, 35, "the sparse-checkout options these cases use")
}

/// `kept/` and `away/`, two sources each, committed and not yet indexed.
fn sparse_layout(repo: &Repo) {
    repo.write("kept/Here.ts", "export const here = 1;\n");
    repo.write("kept/deep/There.ts", "export const there = 1;\n");
    repo.write("away/Gone.ts", "export const gone = 1;\n");
    repo.write("away/deep/AlsoGone.ts", "export const alsoGone = 1;\n");
    repo.commit("init");
}

/// The sources under `away/`, project-relative and sorted.
fn away() -> Vec<String> {
    paths(&["away/Gone.ts", "away/deep/AlsoGone.ts"])
}

/// On a checkout narrowed to `kept/` and indexed: nothing is pending; after
/// `widen` the files it brought in read as added, from the full inventory;
/// after a full sync nothing is pending, from the fast path again.
fn assert_widening_reads_as_added(repo: &Repo, widen: &[&str], context: &str) {
    assert!(
        repo.assert_declines(&format!("{context}: narrowed and indexed"))
            .is_empty()
    );
    repo.git(widen);
    let (pending, source) = repo.pending();
    assert_eq!(
        pending.added,
        away(),
        "{context}: the files the widening brought in, answered by {source:?}"
    );
    assert_eq!(
        source,
        PendingSource::FullInventory,
        "{context}: widened, declined"
    );
    assert_eq!(pending, repo.full(), "{context}: widened");
    repo.sync();
    assert!(
        repo.assert_fast(&format!("{context}: widened, then synced"))
            .is_empty()
    );
}

/// Replace the record in the database file, as an older codegraph wrote it.
fn write_raw_record(root: &Path, record: &serde_json::Value) {
    let db = IndexPaths::resolve(root, codegraph_dir().as_deref())
        .unwrap()
        .current_db();
    let replaced = rusqlite::Connection::open(db)
        .unwrap()
        .execute(
            "UPDATE project_metadata SET value = ?1 WHERE key = ?2",
            rusqlite::params![record.to_string(), GIT_PENDING_KEY],
        )
        .unwrap();
    assert_eq!(replaced, 1, "the record was replaced");
}

/// A project in a folder its repository ignores (upstream #2932): git lists
/// nothing inside it, so an edit and an add there are never candidates. The
/// fast path declines and the full inventory reports both. A sibling folder
/// the repository does not ignore, and a project at the root of a repository
/// that ignores a folder, keep the fast path.
#[test]
fn a_project_in_a_folder_its_repository_ignores_declines() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::with_project("ignored-project", Some("app"));
    fs::write(repo.top.join(".gitignore"), "app/\n").unwrap();
    repo.write("src/index.ts", "export const hello = 1;\n");
    // A second project in the same repository, in a folder nobody ignores.
    let sibling = Repo {
        root: repo.top.join("server"),
        top: repo.top.clone(),
    };
    sibling.write("src/main.ts", "export const main = 1;\n");
    repo.commit("init");
    repo.sync();
    sibling.sync();
    assert!(repo.full().is_empty(), "the ignored folder was indexed");
    assert!(
        repo.pending().0.is_empty(),
        "nothing pending after the index"
    );

    repo.write("src/index.ts", "export const renamed = 1;\n");
    repo.write("src/added.ts", "export const added = 1;\n");
    let (pending, source) = repo.pending();
    assert_eq!(
        (pending.added.clone(), pending.modified.clone()),
        (paths(&["src/added.ts"]), paths(&["src/index.ts"])),
        "an edit and an add in the ignored folder, answered by {source:?}"
    );
    assert_eq!(
        source,
        PendingSource::FullInventory,
        "the ignored folder declines"
    );
    assert_eq!(pending, repo.full());

    sibling.write("src/main.ts", "export const main = 2;\n");
    sibling.write("src/extra.ts", "export const extra = 1;\n");
    let fast = sibling.assert_fast("a sibling folder the repository does not ignore");
    assert_eq!(
        (fast.added, fast.modified),
        (paths(&["src/extra.ts"]), paths(&["src/main.ts"]))
    );

    let root = Repo::new("ignored-project-root");
    root.write(".gitignore", "gen/\n");
    root.write("src/index.ts", "export const hello = 1;\n");
    root.commit("init");
    root.sync();
    root.write("src/index.ts", "export const renamed = 1;\n");
    root.write("src/added.ts", "export const added = 1;\n");
    let fast = root.assert_fast("a project at its repository root");
    assert_eq!(
        (fast.added, fast.modified),
        (paths(&["src/added.ts"]), paths(&["src/index.ts"]))
    );
}

/// A `check-ignore` that fails declines: the fast path cannot tell whether
/// the repository ignores the project's folder.
#[cfg(unix)]
#[test]
fn a_failing_check_ignore_below_the_root_declines() {
    use std::os::unix::fs::PermissionsExt as _;

    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::in_subdir("check-ignore-fails");
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.commit("init");
    repo.sync();
    assert!(
        repo.assert_fast("a folder the repository does not ignore")
            .is_empty()
    );
    let fake = repo.top.with_extension("fake-git");
    // The real git for everything else; `check-ignore` fails as on a fatal error.
    fs::write(
        &fake,
        "#!/bin/sh\nfor a in \"$@\"; do\n  [ \"$a\" = check-ignore ] && exit 128\ndone\nexec git \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    wait_until_executable(&fake);
    git_pending_hooks::set_git_program(Some(fake.clone()));
    let (pending, source) = repo.pending();
    git_pending_hooks::set_git_program(None);
    fs::remove_file(&fake).ok();
    assert_eq!(
        source,
        PendingSource::FullInventory,
        "a failed check-ignore declines"
    );
    assert!(pending.is_empty());
}

/// A widened sparse checkout (upstream #3177) brings files in without a
/// skip-worktree entry, a status line or a commit, so git never names them:
/// the fast path declines until a full sync records the new checkout, and the
/// full inventory reports them. Narrowing still reads as removed, and turning
/// the sparse checkout off, which leaves its patterns as they were, reads as
/// added again.
#[test]
fn a_widened_cone_sparse_checkout_declines_until_a_full_sync() {
    let _hooks = hooks_guard();
    if let Some(reason) = sparse_checkout_unsupported() {
        skip(&reason);
        return;
    }
    let repo = Repo::new("sparse-cone");
    sparse_layout(&repo);
    repo.git(&["sparse-checkout", "set", "--cone", "kept"]);
    repo.sync();
    assert_widening_reads_as_added(&repo, &["sparse-checkout", "add", "away"], "cone");

    repo.git(&["sparse-checkout", "set", "--cone", "kept"]);
    assert_eq!(repo.assert_declines("cone, narrowed").removed, away());
    repo.sync();
    repo.git(&["sparse-checkout", "disable"]);
    let (pending, source) = repo.pending();
    assert_eq!(
        pending.added,
        away(),
        "cone, turned off: answered by {source:?}"
    );
    assert_eq!(
        source,
        PendingSource::FullInventory,
        "cone, turned off, declined"
    );
    assert_eq!(pending, repo.full(), "cone, turned off");
    repo.sync();
    assert!(repo.assert_fast("cone, turned off, then synced").is_empty());
}

/// The same with a sparse index, for a project below its repository root,
/// whose patterns file git names relative to the project.
#[test]
fn a_widened_sparse_index_checkout_below_the_repository_root_declines() {
    let _hooks = hooks_guard();
    if let Some(reason) = sparse_checkout_unsupported() {
        skip(&reason);
        return;
    }
    let repo = Repo::in_subdir("sparse-index");
    sparse_layout(&repo);
    repo.git(&[
        "sparse-checkout",
        "set",
        "--cone",
        "--sparse-index",
        "packages/app/kept",
    ]);
    if !repo
        .git(&["ls-files", "--sparse", "-s"])
        .contains("040000 ")
    {
        skip("git kept a full index after `git sparse-checkout set --sparse-index`");
        return;
    }
    repo.sync();
    assert_widening_reads_as_added(
        &repo,
        &["sparse-checkout", "add", "packages/app/away"],
        "sparse index below the root",
    );
}

/// The same with hand-written patterns rather than cone mode. Turned off
/// once every file is in, it moves no file and leaves the patterns and
/// `core.sparseCheckoutCone` as they were; `core.sparseCheckout` alone says
/// the checkout changed, and the fast path declines until a full sync.
#[test]
fn a_widened_hand_written_sparse_checkout_declines() {
    let _hooks = hooks_guard();
    if let Some(reason) = sparse_checkout_unsupported() {
        skip(&reason);
        return;
    }
    let repo = Repo::new("sparse-patterns");
    sparse_layout(&repo);
    repo.git(&[
        "sparse-checkout",
        "set",
        "--no-cone",
        "/*",
        "!/*/",
        "/kept/",
    ]);
    repo.sync();
    assert_widening_reads_as_added(
        &repo,
        &["sparse-checkout", "add", "/away/"],
        "hand-written patterns",
    );

    repo.git(&["sparse-checkout", "disable"]);
    assert!(
        repo.assert_declines("hand-written patterns, turned off")
            .is_empty()
    );
    repo.sync();
    assert!(
        repo.assert_fast("hand-written patterns, turned off, then synced")
            .is_empty()
    );
}

/// The same in a linked worktree, which keeps its own patterns file in its
/// own git directory rather than the repository's common one.
#[test]
fn a_widened_sparse_checkout_in_a_linked_worktree_declines() {
    let _hooks = hooks_guard();
    if let Some(reason) = sparse_checkout_unsupported() {
        skip(&reason);
        return;
    }
    let main = Repo::new("sparse-linked");
    sparse_layout(&main);
    let path = main.top.with_extension("linked");
    main.git(&["worktree", "add", "-q", "-b", "linked", &git_path(&path)]);
    let top = path.canonicalize().unwrap();
    let linked = Repo {
        root: top.clone(),
        top,
    };
    linked.git(&["sparse-checkout", "set", "--cone", "kept"]);
    let own = linked.git(&["rev-parse", "--git-path", "info/sparse-checkout"]);
    // Both sides in one form: on Windows the repository's path is a verbatim
    // `\\?\C:\...` one, while git prints `C:/...`.
    let own = Path::new(own.trim()).canonicalize().unwrap();
    let common = main.top.join(".git").join("info").canonicalize().unwrap();
    assert!(
        !own.starts_with(&common),
        "the linked worktree's patterns file is its own: {}",
        own.display()
    );
    linked.sync();
    assert_widening_reads_as_added(
        &linked,
        &["sparse-checkout", "add", "away"],
        "linked worktree",
    );
}

/// A record written before the record carried the sparse checkout (version 1)
/// proves nothing about it: status takes the full inventory without an error,
/// an incremental sync still goes through, and the next full sync writes a
/// record the fast path takes again.
#[test]
fn a_record_from_before_the_sparse_checkout_stamp_declines_until_a_full_sync() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("record-v1") else {
        skip("git is not installed");
        return;
    };
    let mut record = raw_record(&repo.root).expect("a record");
    let fields = record.as_object_mut().unwrap();
    fields.remove("sparse");
    fields.insert("v".to_string(), serde_json::json!(1));
    write_raw_record(&repo.root, &record);
    assert!(repo.assert_declines("a version 1 record").is_empty());
    repo.write("src/a.ts", "export const a = 10;\n");
    repo.sync_paths(&["src/a.ts"]);
    assert!(
        repo.assert_declines("a version 1 record, then an incremental sync")
            .is_empty()
    );
    repo.sync();
    assert!(repo.assert_fast("after a full sync").is_empty());
}

/// After the files under `away/` came back without a change to the sparse
/// checkout: they read as added, from the full inventory; after a full sync
/// nothing is pending, from the fast path again.
fn assert_put_back_reads_as_added(repo: &Repo, context: &str) {
    let (pending, source) = repo.pending();
    assert_eq!(
        pending.added,
        away(),
        "{context}: the files put back, answered by {source:?}"
    );
    assert_eq!(source, PendingSource::FullInventory, "{context}: declined");
    assert_eq!(pending, repo.full(), "{context}");
    repo.sync();
    assert!(
        repo.assert_fast(&format!("{context}, then synced"))
            .is_empty()
    );
}

/// Files a sparse checkout left out, put back without changing it: git 2.36
/// and later drop the skip-worktree bit of a file they find in the work tree,
/// and a copy equal to the index leaves no status line or commit, so git never
/// names the files, and the sparse checkout the record holds did not change.
/// A record made while an entry under the project hid its working-tree state
/// declines until a full sync finds none; the fast path then answers again,
/// and sees an edit in the folder put back.
#[test]
fn files_put_back_outside_a_sparse_checkout_decline_until_a_full_sync() {
    let _hooks = hooks_guard();
    if let Some(reason) = git_older_than(
        2,
        36,
        "dropping the skip-worktree bit of a file found in the work tree",
    ) {
        skip(&reason);
        return;
    }
    let repo = Repo::new("sparse-put-back");
    sparse_layout(&repo);
    // Git's default, which drops the bit of a file found outside the patterns.
    repo.git(&["config", "sparse.expectFilesOutsideOfPatterns", "false"]);
    repo.git(&["sparse-checkout", "set", "--cone", "kept"]);
    repo.sync();
    assert!(repo.assert_declines("narrowed and indexed").is_empty());

    repo.git(&["checkout", "--ignore-skip-worktree-bits", "--", "away"]);
    assert_put_back_reads_as_added(&repo, "checked out past the patterns");
    repo.write("away/Gone.ts", "export const gone = 22;\n");
    assert_eq!(
        repo.assert_fast("an edit in the folder put back").modified,
        paths(&["away/Gone.ts"])
    );
    repo.git(&["checkout", "--", "away/Gone.ts"]);

    repo.git(&["sparse-checkout", "reapply"]);
    assert_eq!(repo.assert_declines("narrowed again").removed, away());
    repo.sync();
    for path in away() {
        let committed = repo.git(&["show", &format!("HEAD:{path}")]);
        repo.write(&path, &committed);
    }
    assert_put_back_reads_as_added(&repo, "copied back by hand");
}

/// The same for a file indexed while marked `assume-unchanged`: git did not
/// compare it, so once the mark is dropped and the file is checked out again,
/// equal to the index, no status line or commit names it, though the index
/// holds the edited copy. A record without the flag, as an older build wrote
/// it, declines as well until a full sync.
#[test]
fn a_file_indexed_while_assumed_unchanged_declines_until_a_full_sync() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::new("assumed-unchanged");
    repo.write("src/a.ts", "export const a = 1;\n");
    repo.write("src/b.ts", "export const b = 1;\n");
    repo.commit("init");
    repo.git(&["update-index", "--assume-unchanged", "src/a.ts"]);
    repo.write("src/a.ts", "export const a = 22;\n");
    repo.sync();
    assert!(
        repo.assert_declines("indexed while assumed unchanged")
            .is_empty()
    );

    repo.git(&["update-index", "--no-assume-unchanged", "src/a.ts"]);
    repo.git(&["checkout", "--", "src/a.ts"]);
    let (pending, source) = repo.pending();
    assert_eq!(
        pending.modified,
        paths(&["src/a.ts"]),
        "checked out once the mark was dropped: answered by {source:?}"
    );
    assert_eq!(source, PendingSource::FullInventory, "declined");
    assert_eq!(pending, repo.full());
    repo.sync();
    assert!(repo.assert_fast("then synced").is_empty());

    let mut record = raw_record(&repo.root).expect("a record");
    record.as_object_mut().unwrap().remove("hidden");
    write_raw_record(&repo.root, &record);
    assert!(
        repo.assert_declines("a record without the hidden entries")
            .is_empty()
    );
    repo.sync();
    assert!(repo.assert_fast("after a full sync").is_empty());
}

/// A patterns file the stamp cannot read the way every file in the git
/// directory is read, here one over the 4 MiB cap and, on Unix, a symbolic
/// link, leaves no record, so status takes the full inventory. The sparse
/// checkout is off, so git itself never reads the file.
#[test]
fn an_unreadable_sparse_checkout_patterns_file_leaves_no_record() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("sparse-unreadable") else {
        skip("git is not installed");
        return;
    };
    assert!(repo.record().is_some(), "a full build writes the record");
    let patterns = repo.top.join(".git").join("info").join("sparse-checkout");
    fs::write(&patterns, "#".repeat(4 * 1024 * 1024 + 1)).unwrap();
    repo.sync();
    assert!(repo.record().is_none(), "a patterns file over the cap");
    assert!(
        repo.assert_declines("a patterns file over the cap")
            .is_empty()
    );
    #[cfg(unix)]
    {
        let target = repo.top.join(".git").join("info").join("shared-patterns");
        fs::write(&target, "/*\n").unwrap();
        fs::remove_file(&patterns).unwrap();
        std::os::unix::fs::symlink(&target, &patterns).unwrap();
        repo.sync();
        assert!(repo.record().is_none(), "a patterns file that is a link");
        assert!(
            repo.assert_declines("a patterns file that is a link")
                .is_empty()
        );
    }
    fs::remove_file(&patterns).unwrap();
    repo.sync();
    assert!(
        repo.assert_fast("the patterns file removed, then synced")
            .is_empty()
    );
}

/// A project inside the cone of a linked worktree: the entries the sparse
/// checkout hides lie outside the project, so the fast path answers, and a
/// change of the cone around it moves none of its files. Only the recorded
/// checkout, read from the worktree's own patterns file, says the checkout
/// changed: the fast path declines until a full sync records the new one.
#[test]
fn a_sparse_checkout_changed_around_a_project_inside_the_cone_declines_until_a_full_sync() {
    let _hooks = hooks_guard();
    if let Some(reason) = sparse_checkout_unsupported() {
        skip(&reason);
        return;
    }
    let main = Repo::in_subdir("sparse-around");
    fs::create_dir_all(main.top.join("other")).unwrap();
    fs::write(main.top.join("other/Out.ts"), "export const out = 1;\n").unwrap();
    sparse_layout(&main);
    let path = main.top.with_extension("around");
    main.git(&["worktree", "add", "-q", "-b", "around", &git_path(&path)]);
    let top = path.canonicalize().unwrap();
    let linked = Repo {
        root: top.join("packages/app"),
        top,
    };
    linked.git(&["sparse-checkout", "set", "--cone", "packages/app"]);
    assert!(
        !linked.top.join("other").exists(),
        "the cone leaves other/ out"
    );
    linked.sync();
    assert!(linked.assert_fast("a project inside the cone").is_empty());
    linked.git(&["sparse-checkout", "add", "other"]);
    assert!(
        linked
            .assert_declines("the cone widened around the project")
            .is_empty()
    );
    linked.sync();
    assert!(
        linked
            .assert_fast("widened around the project, then synced")
            .is_empty()
    );
}

/// The rows that make up an index's graph, each table's rows sorted: nodes,
/// edges, unresolved references and files, without timestamps or row ids.
fn canonical_rows(db: &Path) -> Vec<String> {
    // Read-write, so closing it removes the `-wal` and `-shm` files it opened:
    // a read-only connection leaves them behind, and the index then refuses
    // its next reader.
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut rows = Vec::new();
    for (table, query) in [
        (
            "nodes",
            "SELECT id, kind, name, qualified_name, file_path, language, start_line, end_line, \
             start_column, end_column, docstring, signature, visibility, is_exported, is_async, \
             is_static, is_abstract, decorators, type_parameters, return_type FROM nodes",
        ),
        (
            "edges",
            "SELECT source, target, kind, metadata, line, col, provenance FROM edges",
        ),
        (
            "unresolved_refs",
            "SELECT from_node_id, reference_name, reference_kind, line, col, candidates, \
             file_path, language, reference_subkind FROM unresolved_refs",
        ),
        (
            "files",
            "SELECT path, content_hash, language, size, node_count, errors, generated FROM files",
        ),
    ] {
        let mut statement = conn.prepare(query).unwrap();
        let columns = statement.column_count();
        let mut table_rows = statement
            .query_map([], |row| {
                (0..columns)
                    .map(|column| row.get::<_, rusqlite::types::Value>(column))
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap()
            .map(|row| format!("{table} {:?}", row.unwrap()))
            .collect::<Vec<_>>();
        table_rows.sort();
        rows.extend(table_rows);
    }
    rows
}

/// A full sync, then the index equals one built from scratch over the same
/// tree (in its own index root, which every scan leaves out).
fn assert_sync_matches_a_fresh_index(repo: &Repo, context: &str) {
    repo.sync();
    let synced = canonical_rows(
        &IndexPaths::resolve(&repo.root, codegraph_dir().as_deref())
            .unwrap()
            .current_db(),
    );
    let fresh = {
        let _dir = IndexDirGuard::set("cg-fresh-index");
        repo.sync();
        let rows = canonical_rows(
            &IndexPaths::resolve(&repo.root, Some("cg-fresh-index"))
                .unwrap()
                .current_db(),
        );
        // Out of the tree again, so it adds no path to git's or the scan's view.
        fs::remove_dir_all(repo.root.join("cg-fresh-index")).unwrap();
        rows
    };
    assert!(!fresh.is_empty(), "{context}: the fresh index holds rows");
    assert_eq!(
        synced, fresh,
        "{context}: the synced index equals a fresh one"
    );
}

/// Sets a mode on a folder and puts 0755 back on drop, so a failing case
/// still leaves a tree its cleanup can remove.
#[cfg(unix)]
struct ModeGuard(PathBuf);

#[cfg(unix)]
impl ModeGuard {
    fn set(path: &Path, mode: u32) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        Self(path.to_path_buf())
    }
}

#[cfg(unix)]
impl Drop for ModeGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

/// A folder that lost its search bit hides its files from git: `git status`
/// says on stderr that it cannot read them, exits 0 and lists nothing. The
/// fast path declines on the warning, and the full inventory reports the file
/// it can no longer read as modified.
#[cfg(unix)]
#[test]
fn a_folder_that_lost_its_search_bit_declines_the_fast_path() {
    use std::os::unix::fs::MetadataExt as _;

    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::new("search-bit");
    repo.write("src/sub/c.ts", "export const c = 1;\n");
    repo.write(
        "src/uses.ts",
        "import { c } from './sub/c';\nexport const d = c;\n",
    );
    repo.commit("init");
    repo.sync();
    assert!(repo.assert_fast("indexed").is_empty());
    // The owner of a file this process creates is its effective user.
    if fs::metadata(repo.root.join("src/uses.ts")).unwrap().uid() == 0 {
        eprintln!("skipped: running as root, whom no folder mode keeps out");
        return;
    }
    let _mode = ModeGuard::set(&repo.root.join("src/sub"), 0o644);

    let (pending, source) = repo.pending();
    assert_eq!(
        (source, pending.modified.clone()),
        (PendingSource::FullInventory, paths(&["src/sub/c.ts"])),
        "git warns that it cannot read src/sub/c.ts"
    );
    assert_eq!(pending, repo.full(), "the answer is the full inventory's");
    assert_sync_matches_a_fresh_index(&repo, "a folder that lost its search bit");
    assert!(
        repo.assert_declines("synced, the folder still unsearchable")
            .is_empty()
    );
}

/// Run `pending` with a stand-in git that runs the real one, first writing
/// `warning` (a shell command) to stderr when one of its arguments is
/// `trigger`; how long `pending` took comes back too.
#[cfg(unix)]
fn pending_with_a_warning_git(
    repo: &Repo,
    trigger: &str,
    warning: &str,
) -> (PendingChanges, PendingSource, Duration) {
    use std::os::unix::fs::PermissionsExt as _;

    let fake = repo.top.with_extension("warning-git");
    fs::write(
        &fake,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = {trigger} ]; then\n    {warning} >&2\n    break\n  fi\ndone\nexec git \"$@\"\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    wait_until_executable(&fake);
    git_pending_hooks::set_git_program(Some(fake.clone()));
    let started = Instant::now();
    let (pending, source) = repo.pending();
    let took = started.elapsed();
    git_pending_hooks::set_git_program(None);
    fs::remove_file(&fake).ok();
    (pending, source, took)
}

/// `git status` that warns on stderr and still exits 0 may have left out what
/// it could not read: the fast path declines.
#[cfg(unix)]
#[test]
fn a_warning_from_git_status_declines() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("status-warns") else {
        skip("git is not installed");
        return;
    };
    repo.write("src/a.ts", "export const a = 2;\n");
    let (pending, source, _) =
        pending_with_a_warning_git(&repo, "status", "echo 'src/sub/c.ts: Permission denied'");
    assert_eq!(
        source,
        PendingSource::FullInventory,
        "a warning from git status declines"
    );
    assert_eq!(pending, repo.full());
    assert_eq!(pending.modified, paths(&["src/a.ts"]));
}

/// The listing of ignored paths walks the work tree too: a warning there
/// declines as well.
#[cfg(unix)]
#[test]
fn a_warning_from_the_listing_of_ignored_paths_declines() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("ignored-listing-warns") else {
        skip("git is not installed");
        return;
    };
    repo.write("src/a.ts", "export const a = 2;\n");
    let (pending, source, _) = pending_with_a_warning_git(
        &repo,
        "--ignored",
        "echo 'warning: could not open directory src/sub/: Permission denied'",
    );
    assert_eq!(
        source,
        PendingSource::FullInventory,
        "a warning from the ignored listing declines"
    );
    assert_eq!(pending, repo.full());
    assert_eq!(pending.modified, paths(&["src/a.ts"]));
}

/// A megabyte of warnings, far more than a pipe holds, is read as git writes
/// it: git finishes and the fast path declines well within git's timeout.
#[cfg(unix)]
#[test]
fn a_megabyte_of_warnings_from_git_status_declines_within_the_timeout() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("status-warns-loudly") else {
        skip("git is not installed");
        return;
    };
    let (pending, source, took) =
        pending_with_a_warning_git(&repo, "status", "head -c 1048576 /dev/zero | tr '\\000' w");
    assert_eq!(
        source,
        PendingSource::FullInventory,
        "a warning from git status declines"
    );
    assert!(pending.is_empty());
    assert!(
        took < Duration::from_secs(10),
        "git finished writing its warnings within its 10 s timeout, took {took:?}"
    );
}

/// Only the commands that walk the work tree answer for what git could not
/// read; a megabyte of warnings from another one is read and set aside, and
/// the fast path answers.
#[cfg(unix)]
#[test]
fn a_megabyte_of_warnings_from_another_git_command_keeps_the_fast_path() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("rev-parse-warns-loudly") else {
        skip("git is not installed");
        return;
    };
    repo.write("src/a.ts", "export const a = 2;\n");
    let (pending, source, _) = pending_with_a_warning_git(
        &repo,
        "rev-parse",
        "head -c 1048576 /dev/zero | tr '\\000' w",
    );
    assert_eq!(
        source,
        PendingSource::GitFastPath,
        "a warning from rev-parse does not decline"
    );
    assert_eq!(pending, repo.full());
    assert_eq!(pending.modified, paths(&["src/a.ts"]));
}

/// The fast path answers, reporting `removed`, and agrees with the full
/// inventory.
fn assert_fast_removes(repo: &Repo, removed: &[&str], context: &str) {
    let (pending, source) = repo.pending();
    assert_eq!(
        (source, pending.removed.clone()),
        (PendingSource::GitFastPath, paths(removed)),
        "{context}: the fast path reports the deletion"
    );
    assert_eq!(pending, repo.full(), "{context}: the inventory agrees");
}

/// A file under a nested `.gitignore` the scan keeps, deleted after it was
/// indexed: git lists an ignored path only while it exists, so only the
/// record the last full sync wrote names it, as a file git did not track.
/// An edit to it, while it exists, reads as modified.
#[test]
fn a_deleted_file_a_nested_gitignore_ignores_reads_as_removed() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::new("ignored-file-deleted");
    repo.write("sub/.gitignore", "*.gen.ts\n");
    repo.write("sub/tracked.ts", "export const t = 1;\n");
    repo.write("sub/x.gen.ts", "export const x = 1;\n");
    repo.commit("init");
    repo.sync();
    assert!(repo.full().is_empty(), "the ignored file was indexed");

    repo.write("sub/x.gen.ts", "export const x = 2;\n");
    assert_eq!(
        repo.assert_declines("an edit to a file git ignores")
            .modified,
        paths(&["sub/x.gen.ts"])
    );
    repo.sync();

    fs::remove_file(repo.root.join("sub/x.gen.ts")).unwrap();
    assert_fast_removes(
        &repo,
        &["sub/x.gen.ts"],
        "a deleted file a nested .gitignore ignores",
    );
    assert_sync_matches_a_fresh_index(&repo, "a deleted ignored file");
}

/// The same for a folder a nested `.gitignore` ignores, deleted whole.
#[test]
fn a_deleted_folder_a_nested_gitignore_ignores_reads_as_removed() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::new("ignored-folder-deleted");
    repo.write("sub/.gitignore", "gen/\n");
    repo.write("sub/tracked.ts", "export const t = 1;\n");
    repo.write("sub/gen/g.ts", "export const g = 1;\n");
    repo.commit("init");
    repo.sync();
    assert!(repo.full().is_empty(), "the ignored folder was indexed");

    fs::remove_dir_all(repo.root.join("sub/gen")).unwrap();
    assert_fast_removes(
        &repo,
        &["sub/gen/g.ts"],
        "a deleted folder a nested .gitignore ignores",
    );
    assert_sync_matches_a_fresh_index(&repo, "a deleted ignored folder");
}

/// A project in a folder its repository ignores, kept out of the ignored
/// state by a force-added tracked file: an untracked file there, deleted
/// after it was indexed, reads as removed. The project sits below the work
/// tree's root, so git's paths are rebased onto it.
#[test]
fn a_deleted_untracked_file_in_an_ignored_project_folder_reads_as_removed() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::with_project("ignored-project-file-deleted", Some("app"));
    fs::write(repo.top.join(".gitignore"), "app/\n").unwrap();
    repo.write("src/keep.ts", "export const keep = 1;\n");
    repo.write("src/other.ts", "export const other = 1;\n");
    repo.git(&["add", ".gitignore"]);
    repo.git(&["add", "-f", "app/src/keep.ts"]);
    repo.git(&["commit", "-q", "-m", "init"]);
    repo.sync();
    assert!(
        repo.assert_declines("an ignored file the scan keeps")
            .is_empty()
    );

    fs::remove_file(repo.root.join("src/other.ts")).unwrap();
    assert_fast_removes(
        &repo,
        &["src/other.ts"],
        "a deleted untracked file in an ignored project folder",
    );
    assert_sync_matches_a_fresh_index(&repo, "a deleted file in an ignored project folder");
}

/// A project whose stored files git all tracks gains no candidate: a clean
/// Shopify theme, whose marker would decline as a candidate, keeps the fast
/// path at the root of its work tree and below it.
#[test]
fn a_project_of_tracked_files_gains_no_candidates() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    for repo in [
        Repo::new("tracked-theme"),
        Repo::in_subdir("tracked-theme-below"),
    ] {
        repo.write(
            "layout/theme.liquid",
            "<html>{{ content_for_layout }}</html>\n",
        );
        repo.write("sections/main.liquid", "<main></main>\n");
        repo.write(
            "templates/index.json",
            "{\"sections\":{\"main\":{\"type\":\"main\"}},\"order\":[\"main\"]}",
        );
        repo.commit("init");
        repo.sync();
        let stored = repo.store().file_paths().unwrap();
        assert!(
            stored.iter().any(|path| path == "layout/theme.liquid"),
            "the marker is a stored row: {stored:?}"
        );
        assert!(
            repo.assert_fast("a clean theme of tracked files")
                .is_empty()
        );
    }
}

/// A project with a file a nested `.gitignore` ignores and the scan keeps,
/// beside a tracked one, indexed.
fn indexed_with_an_ignored_file(tag: &str) -> Option<Repo> {
    if !git_available() {
        skip("git is not installed");
        return None;
    }
    let repo = Repo::new(tag);
    repo.write("sub/.gitignore", "*.gen.ts\n");
    repo.write("sub/tracked.ts", "export const t = 1;\n");
    repo.write("sub/x.gen.ts", "export const x = 1;\n");
    repo.commit("init");
    repo.sync();
    Some(repo)
}

/// A record an older codegraph wrote (version 2) leaves out the stored rows
/// git did not track, so it cannot name a deleted file git ignores: status
/// takes the full inventory, an incremental sync forgets the record, and the
/// next full sync writes one the fast path takes again.
#[test]
fn a_record_from_before_untracked_rows_were_recorded_declines_until_a_full_sync() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed_with_an_ignored_file("record-v2") else {
        return;
    };
    let mut record = raw_record(&repo.root).expect("a record");
    let fields = record.as_object_mut().unwrap();
    fields.insert("v".to_string(), serde_json::json!(2));
    fields
        .get_mut("dirty")
        .and_then(serde_json::Value::as_array_mut)
        .unwrap()
        .retain(|path| path.as_str() != Some("sub/x.gen.ts"));
    write_raw_record(&repo.root, &record);

    fs::remove_file(repo.root.join("sub/x.gen.ts")).unwrap();
    let (pending, source) = repo.pending();
    assert_eq!(
        (source, pending.removed.clone()),
        (PendingSource::FullInventory, paths(&["sub/x.gen.ts"])),
        "a version 2 record: the full inventory reports the deletion"
    );
    assert_eq!(pending, repo.full(), "a version 2 record");

    repo.write("sub/tracked.ts", "export const t = 2;\n");
    repo.sync_paths(&["sub/tracked.ts"]);
    assert_eq!(
        repo.record(),
        None,
        "an incremental sync forgets a version 2 record"
    );
    assert_eq!(
        repo.assert_declines("after an incremental sync").removed,
        paths(&["sub/x.gen.ts"])
    );
    repo.sync();
    assert!(repo.assert_fast("after a full sync").is_empty());
}

/// A stored file git stops tracking after the record was made, here one a
/// nested `.gitignore` ignores that was force-added: the commit that drops it
/// names it, so its deletion reads as removed although git no longer lists
/// the path.
#[test]
fn a_file_git_stops_tracking_after_the_record_reads_as_removed_once_deleted() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::new("untracked-after-record");
    repo.write("sub/.gitignore", "*.gen.ts\n");
    repo.write("sub/tracked.ts", "export const t = 1;\n");
    repo.write("sub/y.gen.ts", "export const y = 1;\n");
    repo.git(&["add", "-A"]);
    repo.git(&["add", "-f", "sub/y.gen.ts"]);
    repo.git(&["commit", "-q", "-m", "init"]);
    repo.sync();
    assert!(repo.assert_fast("an ignored file git tracks").is_empty());

    repo.git(&["rm", "-q", "--cached", "sub/y.gen.ts"]);
    repo.git(&["commit", "-q", "-m", "stop tracking y"]);
    assert!(
        repo.assert_declines("an ignored file git stopped tracking")
            .is_empty()
    );

    fs::remove_file(repo.root.join("sub/y.gen.ts")).unwrap();
    assert_fast_removes(
        &repo,
        &["sub/y.gen.ts"],
        "a file git stopped tracking after the record, deleted",
    );
    assert_sync_matches_a_fresh_index(&repo, "a file git stopped tracking, deleted");
}

/// A file git ignores and the scan keeps, added by an incremental sync after
/// the record was made: the sync records the path it handles, so the file's
/// deletion reads as removed.
#[test]
fn an_ignored_file_an_incremental_sync_added_reads_as_removed_once_deleted() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed_with_an_ignored_file("ignored-added-incrementally") else {
        return;
    };
    fs::remove_file(repo.root.join("sub/x.gen.ts")).unwrap();
    repo.sync();
    assert!(repo.assert_fast("no ignored file left").is_empty());

    repo.write("sub/new.gen.ts", "export const n = 1;\n");
    assert_eq!(
        repo.assert_declines("a new file git ignores").added,
        paths(&["sub/new.gen.ts"])
    );
    repo.sync_paths(&["sub/new.gen.ts"]);
    assert!(repo.full().is_empty(), "the incremental sync stored it");

    fs::remove_file(repo.root.join("sub/new.gen.ts")).unwrap();
    assert_fast_removes(
        &repo,
        &["sub/new.gen.ts"],
        "an ignored file an incremental sync added, deleted",
    );
    assert_sync_matches_a_fresh_index(&repo, "an ignored file added incrementally, deleted");
}

/// A file git ignores, force-added and committed while a full sync ran, then
/// dropped from git again and deleted: git did not track it when the build
/// started, at the commit the record names, so the record names it, and its
/// deletion reads as removed. Neither the commit the record names nor HEAD
/// holds the file, so no diff names it.
#[test]
fn an_ignored_file_git_tracked_only_while_the_build_ran_reads_as_removed_once_deleted() {
    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::new("ignored-tracked-during-build");
    repo.write("sub/.gitignore", "*.gen.ts\n");
    repo.write("sub/tracked.ts", "export const t = 1;\n");
    repo.write("sub/x.gen.ts", "export const x = 1;\n");
    repo.commit("init");
    git_pending_hooks::set_after_git_begin(Some(Box::new(|root| {
        git_in(root, &["add", "-f", "sub/x.gen.ts"]);
        git_in(root, &["commit", "-q", "-m", "track x"]);
    })));
    repo.sync();
    git_pending_hooks::set_after_git_begin(None);
    assert!(
        repo.git(&["ls-files", "sub/x.gen.ts"]).contains("x.gen.ts"),
        "git tracked the file once the build ended"
    );

    repo.git(&["rm", "-q", "--cached", "sub/x.gen.ts"]);
    repo.git(&["commit", "-q", "-m", "stop tracking x"]);
    fs::remove_file(repo.root.join("sub/x.gen.ts")).unwrap();
    assert_fast_removes(
        &repo,
        &["sub/x.gen.ts"],
        "an ignored file git tracked only while the build ran, deleted",
    );
    assert_sync_matches_a_fresh_index(&repo, "an ignored file tracked during the build, deleted");
}

/// A file git ignores, force-added and committed while a full sync is still
/// reading git's state (here right after its `git status`, through a stand-in
/// git), then dropped from git again and deleted. The record names the commit
/// HEAD was before that, which does not hold the file, so the record must name
/// the file too: no diff or status line does once it is deleted.
#[cfg(unix)]
#[test]
fn an_ignored_file_committed_while_the_build_reads_git_reads_as_removed_once_deleted() {
    use std::os::unix::fs::PermissionsExt as _;

    let _hooks = hooks_guard();
    if !git_available() {
        skip("git is not installed");
        return;
    }
    let repo = Repo::new("ignored-committed-during-git-capture");
    repo.write("sub/.gitignore", "*.gen.ts\n");
    repo.write("sub/tracked.ts", "export const t = 1;\n");
    repo.write("sub/x.gen.ts", "export const x = 1;\n");
    repo.commit("init");
    let init = repo.git(&["rev-parse", "HEAD"]).trim().to_string();

    // On its first `git status`, the stand-in runs it, then commits the
    // ignored file (quietly: a word on stderr would decline the capture).
    let fake = repo.top.with_extension("racing-git");
    let done = repo.top.with_extension("racing-git-done");
    let commit_quietly =
        "git -c user.name=cg -c user.email=cg@example.invalid -c commit.gpgsign=false";
    fs::write(
        &fake,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = status ] && [ ! -e '{done}' ]; then\n    : > '{done}'\n    git \"$@\"\n    rc=$?\n    {commit_quietly} add -f sub/x.gen.ts >/dev/null 2>&1\n    {commit_quietly} commit -q -m 'track x' >/dev/null 2>&1\n    exit $rc\n  fi\ndone\nexec git \"$@\"\n",
            done = done.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    wait_until_executable(&fake);
    git_pending_hooks::set_git_program(Some(fake.clone()));
    repo.sync();
    git_pending_hooks::set_git_program(None);
    fs::remove_file(&fake).ok();
    assert!(done.exists(), "the stand-in git ran git status");
    fs::remove_file(&done).ok();
    assert!(
        repo.git(&["ls-files", "sub/x.gen.ts"]).contains("x.gen.ts"),
        "git tracked the file once the build ended"
    );
    assert_eq!(
        repo.record().expect("a git record")["commit"],
        serde_json::json!(init),
        "the record names the commit from before the file was committed"
    );

    repo.git(&["rm", "-q", "--cached", "sub/x.gen.ts"]);
    repo.git(&["commit", "-q", "-m", "stop tracking x"]);
    fs::remove_file(repo.root.join("sub/x.gen.ts")).unwrap();
    assert_fast_removes(
        &repo,
        &["sub/x.gen.ts"],
        "an ignored file committed while the build read git, deleted",
    );
    assert_sync_matches_a_fresh_index(
        &repo,
        "an ignored file committed while the build read git, deleted",
    );
}

/// Run `pending` under git's `timeout` with a stand-in git that, on the
/// command `on`, first leaves a background process behind holding one of
/// git's pipes open
/// (`held`: 1 stdout, 2 stderr; the other goes to `/dev/null`), as a hook or
/// a wrapper's `cmd >/dev/null &` does, then runs the real git. The answer and
/// how long it took, or `None` when `pending` had not returned after `bound`;
/// then how many background processes the stand-in started. Each one ends by
/// itself after a minute and is killed before this returns, so a `pending`
/// still waiting on its pipe returns too.
#[cfg(unix)]
fn pending_with_a_git_that_leaves_a_pipe_open(
    repo: &Repo,
    on: &str,
    held: u8,
    timeout: Duration,
    bound: Duration,
) -> (Option<(PendingChanges, PendingSource, Duration)>, usize) {
    use std::os::unix::fs::PermissionsExt as _;

    let fake = repo.top.with_extension("lingering-git");
    let pids = repo.top.with_extension("lingering-pids");
    let closed = if held == 1 { 2 } else { 1 };
    fs::write(
        &fake,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = {on} ]; then\n    ( exec sleep 60 ) {closed}>/dev/null </dev/null &\n    echo $! >> '{pids}'\n    break\n  fi\ndone\nexec git \"$@\"\n",
            pids = pids.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    wait_until_executable(&fake);
    git_pending_hooks::set_git_program(Some(fake.clone()));
    git_pending_hooks::set_git_timeout(Some(timeout));
    let answer = std::thread::scope(|scope| {
        let (sender, receiver) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let started = Instant::now();
            let (pending, source) = repo.pending();
            let _ = sender.send((pending, source, started.elapsed()));
        });
        let answer = receiver.recv_timeout(bound).ok();
        for pid in fs::read_to_string(&pids).unwrap_or_default().lines() {
            let _ = Command::new("kill").arg(pid.trim()).status();
        }
        answer
    });
    git_pending_hooks::set_git_program(None);
    git_pending_hooks::set_git_timeout(None);
    let started = fs::read_to_string(&pids)
        .unwrap_or_default()
        .lines()
        .count();
    fs::remove_file(&fake).ok();
    fs::remove_file(&pids).ok();
    (answer, started)
}

/// Git has exited but a process it left behind holds the pipe `held` open, so
/// that pipe never ends: the wait for git's output shares git's deadline, and
/// the full inventory answers once it passes.
#[cfg(unix)]
fn assert_a_pipe_left_open_declines_at_the_deadline(held: u8, tag: &str, context: &str) {
    let _hooks = hooks_guard();
    let Some(repo) = indexed(tag) else {
        skip("git is not installed");
        return;
    };
    repo.write("src/a.ts", "export const a = 2;\n");
    let timeout = Duration::from_secs(2);
    let bound = Duration::from_secs(20);
    let (answer, started) =
        pending_with_a_git_that_leaves_a_pipe_open(&repo, "status", held, timeout, bound);
    assert_eq!(
        started, 1,
        "{context}: the stand-in git left one process behind"
    );
    let Some((pending, source, took)) = answer else {
        panic!(
            "{context}: pending had not returned after {bound:?}, with git's deadline at {timeout:?}"
        );
    };
    assert_eq!(source, PendingSource::FullInventory, "{context}: declined");
    assert!(
        took >= timeout,
        "{context}: the output was waited on until git's deadline, took {took:?}"
    );
    assert_eq!(pending, repo.full(), "{context}");
    assert_eq!(pending.modified, paths(&["src/a.ts"]), "{context}");
}

#[cfg(unix)]
#[test]
fn a_git_that_leaves_its_stderr_open_declines_at_its_deadline() {
    assert_a_pipe_left_open_declines_at_the_deadline(2, "stderr-left-open", "stderr held open");
}

#[cfg(unix)]
#[test]
fn a_git_that_leaves_its_stdout_open_declines_at_its_deadline() {
    assert_a_pipe_left_open_declines_at_the_deadline(1, "stdout-left-open", "stdout held open");
}

/// Only the commands that walk the work tree answer for what git wrote on
/// stderr, so only they wait for it: a process `rev-parse` leaves behind
/// holding stderr open delays nothing, and the fast path answers.
#[cfg(unix)]
#[test]
fn a_stderr_another_git_command_leaves_open_keeps_the_fast_path() {
    let _hooks = hooks_guard();
    let Some(repo) = indexed("rev-parse-stderr-left-open") else {
        skip("git is not installed");
        return;
    };
    repo.write("src/a.ts", "export const a = 2;\n");
    let timeout = Duration::from_secs(2);
    let bound = Duration::from_secs(20);
    let (answer, started) =
        pending_with_a_git_that_leaves_a_pipe_open(&repo, "rev-parse", 2, timeout, bound);
    assert!(started >= 1, "the stand-in git left a process behind");
    let Some((pending, source, took)) = answer else {
        panic!("pending had not returned after {bound:?}, with git's deadline at {timeout:?}");
    };
    assert_eq!(
        source,
        PendingSource::GitFastPath,
        "a stderr rev-parse leaves open does not decline"
    );
    assert!(
        took < timeout,
        "nothing waited on the stderr rev-parse left open, took {took:?}"
    );
    assert_eq!(pending, repo.full());
    assert_eq!(pending.modified, paths(&["src/a.ts"]));
}
