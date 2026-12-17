//! A relative `projectPath` in a session a proxy attached to a project's
//! daemon is read against the folder the session started in, as a direct
//! session reads it. The daemon runs in the folder of whichever process
//! started it, which need not be the session's: one daemon serves sessions
//! that started in different folders of its project, and a project's daemon
//! may have been started for a call of another project's session.
//!
//! Real `serve --mcp` sessions over stdio with the daemon on and the watcher
//! off, a private home and registries; every daemon a test caused is waited
//! for until it exits.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::walk_support::{
    GUARD, Scratch, Session, daemon_pid, init, is_error, path_arg, text, wait_for_daemon,
};

/// The file each fixture project holds under `src/`, and the project.
const OWNERS: &[(&str, &str)] = &[
    ("a.ts", "proj"),
    ("b.ts", "other"),
    ("c.ts", "other3"),
    ("p.ts", "proj2"),
    ("q.ts", "other2"),
];

/// `<name>/src/<file>`, indexed when `indexed`.
fn project(scratch: &Scratch, name: &str, indexed: bool) -> PathBuf {
    let (file, _) = OWNERS
        .iter()
        .find(|(_, owner)| *owner == name)
        .expect("a fixture project");
    let project = scratch.dir(name);
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(
        project.join("src").join(file),
        format!("export function {name}Only() {{ return 1; }}\n"),
    )
    .unwrap();
    if indexed {
        init(scratch, &project);
    }
    project
}

/// A `serve --mcp` session in `cwd` with the daemon on: the first one of a
/// project starts its daemon, a later one is proxied to it.
fn daemon_session(scratch: &Scratch, cwd: &Path, label: &str) -> Session {
    let mut command = super::walk_support::command(scratch);
    command
        .args(["serve", "--mcp"])
        .current_dir(cwd)
        .env_remove("CODEGRAPH_NO_DAEMON")
        .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "1000")
        .env("CODEGRAPH_DEBUG", "1");
    Session::start(command, scratch, label)
}

/// Which fixture project a `codegraph_files` result lists the files of, or
/// `not indexed` for the not-indexed error.
fn answered_by(result: &Value) -> String {
    let body = text(result);
    if is_error(result) {
        return if body.contains("No indexed project found") {
            "not indexed".to_string()
        } else {
            format!("error: {body}")
        };
    }
    let owners: Vec<&str> = OWNERS
        .iter()
        .filter(|(file, _)| body.contains(file))
        .map(|(_, owner)| *owner)
        .collect();
    if owners.is_empty() {
        format!("none: {body}")
    } else {
        owners.join(",")
    }
}

/// The daemons of `projects`, each recorded when [`Self::note`] sees it and
/// waited for, within [`GUARD`], to exit once its last session ended; on
/// drop as well, so a failed assertion leaves none running in a folder the
/// scratch then removes.
struct Daemons {
    projects: Vec<PathBuf>,
    seen: RefCell<Vec<u32>>,
}

impl Daemons {
    fn new(projects: &[&Path]) -> Self {
        Self {
            projects: projects
                .iter()
                .map(|project| project.to_path_buf())
                .collect(),
            seen: RefCell::new(Vec::new()),
        }
    }

    /// Record the daemon each project has now.
    fn note(&self) {
        for project in &self.projects {
            if let Some(pid) = daemon_pid(project) {
                let mut seen = self.seen.borrow_mut();
                if !seen.contains(&pid) {
                    seen.push(pid);
                }
            }
        }
    }

    /// Wait, within [`GUARD`], for every daemon seen to exit: the ones still
    /// running when the guard ran out.
    fn wait_for_exit(&self) -> Vec<u32> {
        let deadline = Instant::now() + GUARD;
        loop {
            self.note();
            let running: Vec<u32> = self
                .seen
                .borrow()
                .iter()
                .copied()
                .filter(|&pid| codegraph_daemon::is_process_alive(pid))
                .collect();
            if running.is_empty() || Instant::now() >= deadline {
                return running;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Daemons {
    fn drop(&mut self) {
        let running = self.wait_for_exit();
        if !running.is_empty() {
            eprintln!("daemons {running:?} did not exit within {GUARD:?}");
        }
    }
}

/// The processes whose command line names a path under `scratch`: a
/// daemon is started with `--path <project>`.
#[cfg(target_os = "linux")]
fn processes_under(scratch: &Path) -> Vec<u32> {
    use std::os::unix::ffi::OsStrExt;
    let needle = scratch.as_os_str().as_bytes();
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(cmdline) = fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        if pid != std::process::id()
            && cmdline
                .split(|&byte| byte == 0)
                .any(|arg| arg.starts_with(needle))
        {
            found.push(pid);
        }
    }
    found
}

/// After every session ended: each daemon exited, and on Linux no process
/// names the scratch any more.
fn assert_all_exited(daemons: &Daemons, scratch: &Scratch) {
    let running = daemons.wait_for_exit();
    assert!(
        running.is_empty(),
        "daemons {running:?} did not exit within {GUARD:?}"
    );
    #[cfg(target_os = "linux")]
    {
        let left = processes_under(scratch.path());
        assert!(left.is_empty(), "processes left in the scratch: {left:?}");
    }
    #[cfg(not(target_os = "linux"))]
    let _ = scratch;
}

/// The test's premise, where it can be read: the daemon `pid` runs in
/// `folder`, not in the folder of the session that is then proxied to it.
#[cfg(target_os = "linux")]
fn assert_runs_in(pid: u32, folder: &Path) {
    let cwd = fs::read_link(format!("/proc/{pid}/cwd")).unwrap();
    assert_eq!(cwd, folder, "the daemon {pid} runs in another folder");
}

#[cfg(not(target_os = "linux"))]
fn assert_runs_in(_pid: u32, _folder: &Path) {}

/// Ask each `(projectPath, expected project)` of `calls` in a session in
/// `start` proxied to the running daemon; the mismatches, as
/// `(label, projectPath, expected, answered)`.
fn ask_proxied(
    scratch: &Scratch,
    start: &Path,
    label: &str,
    calls: &[(&str, &str)],
) -> Vec<(String, String, String, String)> {
    let mut session = daemon_session(scratch, start, label);
    let answers: Vec<(&str, &str, String)> = calls
        .iter()
        .map(|&(raw, expected)| {
            let result = session.call("codegraph_files", json!({ "projectPath": raw }));
            (raw, expected, answered_by(&result))
        })
        .collect();
    assert!(
        session.stderr().contains("attaching to existing daemon"),
        "{label}: the session was not proxied; stderr:\n{}",
        session.stderr()
    );
    session.finish();
    answers
        .into_iter()
        .filter(|(_, expected, answered)| answered != expected)
        .map(|(raw, expected, answered)| {
            (
                label.to_string(),
                raw.to_string(),
                expected.to_string(),
                answered,
            )
        })
        .collect()
}

/// One daemon, started from `proj/src/deep`, serves sessions that started
/// in `proj` and in `proj/src`: each reads a relative `projectPath` against
/// its own start, so a sibling of `proj` is answered by its own index or not
/// at all, never by `proj`'s.
#[test]
fn a_proxied_session_reads_a_relative_project_path_against_the_folder_it_started_in() {
    let scratch = Scratch::new("proxied-start");
    let proj = project(&scratch, "proj", true);
    let deep = proj.join("src/deep");
    fs::create_dir_all(&deep).unwrap();
    let other = project(&scratch, "other", true);
    project(&scratch, "other3", false);
    let daemons = Daemons::new(&[&proj, &other]);

    // The first session, in `proj/src/deep`, starts the project's daemon
    // there and stays open, so later sessions are proxied to that daemon.
    let mut first = daemon_session(&scratch, &deep, "first");
    let pid = wait_for_daemon(&proj);
    daemons.note();
    assert_runs_in(pid, &deep);

    let mut mismatches = ask_proxied(
        &scratch,
        &proj,
        "from-proj",
        &[
            ("../other", "other"),
            ("src/../../other", "other"),
            ("../other3", "not indexed"),
            (".", "proj"),
            ("src", "proj"),
        ],
    );
    daemons.note();
    mismatches.extend(ask_proxied(
        &scratch,
        &proj.join("src"),
        "from-proj-src",
        &[
            ("../../other", "other"),
            ("x/../../../other", "other"),
            ("../../other3", "not indexed"),
            ("..", "proj"),
        ],
    ));
    daemons.note();
    first.finish();
    assert_all_exited(&daemons, &scratch);
    assert!(
        mismatches.is_empty(),
        "(session, projectPath, expected, answered): {mismatches:#?}"
    );
}

/// `proj2`'s daemon is started for a call of a session in `other2`, so it
/// runs in `other2`; a session that then starts in `proj2` is proxied to it
/// and its relative `projectPath` names `proj2`'s folders, never `other2`'s.
#[test]
fn a_proxied_session_reads_its_own_folders_when_another_project_started_the_daemon() {
    let scratch = Scratch::new("proxied-other");
    let proj2 = project(&scratch, "proj2", true);
    let other2 = project(&scratch, "other2", true);
    let daemons = Daemons::new(&[&proj2, &other2]);

    let mut asker = daemon_session(&scratch, &other2, "asker");
    let asked = asker.call(
        "codegraph_files",
        json!({ "projectPath": path_arg(&proj2) }),
    );
    daemons.note();
    assert_eq!(answered_by(&asked), "proj2", "{asked}");
    let pid = wait_for_daemon(&proj2);
    daemons.note();
    assert_runs_in(pid, &other2);

    let mismatches = ask_proxied(
        &scratch,
        &proj2,
        "from-proj2",
        &[
            ("src", "proj2"),
            ("src/p.ts", "proj2"),
            ("src/missing/x.ts", "proj2"),
            (".", "proj2"),
            ("nope", "proj2"),
        ],
    );
    daemons.note();
    asker.finish();
    assert_all_exited(&daemons, &scratch);
    assert!(
        mismatches.is_empty(),
        "(session, projectPath, expected, answered): {mismatches:#?}"
    );
}
