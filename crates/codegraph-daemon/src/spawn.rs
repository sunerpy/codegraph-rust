use std::fs::OpenOptions;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result};
use codegraph_core::managed_file::open_append_regular;

use crate::CODEGRAPH_DAEMON_INTERNAL;
use crate::paths::daemon_log_path;

/// Env var the detached HTTP child reads to know it IS the background server and
/// must run the foreground serve path (NOT re-detach). Set on the spawned child
/// by [`spawn_detached_http`]; the CLI checks it before deciding to detach.
pub const CODEGRAPH_HTTP_DETACH_INTERNAL: &str = "CODEGRAPH_HTTP_DETACH_INTERNAL";

/// Env var the daemon child reads to disable its live file watcher. Kept in
/// sync with `codegraph_watch::CODEGRAPH_NO_WATCH`; duplicated here so the
/// daemon crate does not need to depend on codegraph-watch just for a string.
const CODEGRAPH_NO_WATCH: &str = "CODEGRAPH_NO_WATCH";

/// Internal marker used only when a lazy explicit-project service starts a
/// daemon. That caller performs the mandatory first catch-up synchronously, so
/// the daemon must subscribe its watcher but skip its usual duplicate startup
/// catch-up pass.
pub const CODEGRAPH_SKIP_STARTUP_CATCHUP: &str = "CODEGRAPH_SKIP_STARTUP_CATCHUP";

/// Env var an MCP host sets in a stdio server's environment to turn automatic
/// initialization on (exactly `1`): a session started in an unindexed git
/// repository root builds that root's index the first time a tool call needs
/// it. Only the stdio front end reads it. A daemon serves the sessions of
/// every client and never builds an index, so it is never started with it.
pub const CODEGRAPH_MCP_AUTO_INIT: &str = "CODEGRAPH_MCP_AUTO_INIT";

/// Internal marker the `codegraph init` an automatic initialization starts
/// runs with ([`spawn_detached_auto_init`]): it builds quietly, only an index
/// that is still missing, and exits 75 when another process holds or is
/// creating the index.
pub const CODEGRAPH_AUTO_INIT_INTERNAL: &str = "CODEGRAPH_AUTO_INIT_INTERNAL";

/// Internal variable that hands the `codegraph init` of an automatic
/// initialization the project identity (`IndexPaths::project_identity`) of
/// the folder the MCP session checked. That `init` reads it only with
/// [`CODEGRAPH_AUTO_INIT_INTERNAL`]`=1`, and builds nothing, exiting 1, when
/// it is missing or empty or the folder it resolves has another identity.
pub const CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY: &str = "CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY";

#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Spawn a detached background daemon by re-invoking `exe serve --mcp --path
/// <root>` with `CODEGRAPH_DAEMON_INTERNAL=1`. When the index root already exists,
/// stdout+stderr append to `.codegraph/daemon.log`; otherwise they use the null
/// sink rather than creating an index namespace solely for logging. The child is
/// detached from this process group and a tiny reaper thread waits for its exit.
/// The executable path is a parameter so the daemon crate stays testable; the
/// CLI passes `std::env::current_exe()?`.
///
/// `no_watch` forwards the `--no-watch` intent to the detached child EXPLICITLY
/// via `Command.env` instead of mutating this process's global environment.
/// When `true`, the child sees `CODEGRAPH_NO_WATCH=1` and disables its live
/// file watcher, exactly as if the flag had been inherited — but without any
/// global-env mutation in the parent.
pub fn spawn_detached_daemon(exe: &Path, root: &Path, no_watch: bool) -> Result<()> {
    spawn_detached_daemon_inner(exe, root, no_watch, false)
}

/// Spawn a daemon for lazy explicit-`projectPath` services. The daemon owns the
/// watcher immediately but skips its background catch-up because the caller
/// waits for one synchronous catch-up before returning the first tool result.
pub fn spawn_detached_daemon_for_project_service(
    exe: &Path,
    root: &Path,
    no_watch: bool,
) -> Result<()> {
    spawn_detached_daemon_inner(exe, root, no_watch, true)
}

fn spawn_detached_daemon_inner(
    exe: &Path,
    root: &Path,
    no_watch: bool,
    skip_startup_catch_up: bool,
) -> Result<()> {
    let mut command = daemon_command(exe, root, no_watch, skip_startup_catch_up)?;
    let mut child = command
        .spawn()
        .with_context(|| format!("spawning detached daemon via {}", exe.display()))?;
    let _reaper = std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The detached daemon [`spawn_detached_daemon_inner`] starts: `exe serve
/// --mcp --path <root>` with `CODEGRAPH_DAEMON_INTERNAL=1`, its output on the
/// project's daemon log, and the session's [`CODEGRAPH_MCP_AUTO_INIT`]
/// removed, since a daemon never builds an index.
fn daemon_command(
    exe: &Path,
    root: &Path,
    no_watch: bool,
    skip_startup_catch_up: bool,
) -> Result<Command> {
    // Resolved once, fail-closed: the log target must be the project's own v2
    // rendezvous log, never a reconstructed path.
    let log_path = daemon_log_path(root)?;
    // console-window-guard: `detach` starts it with no console (DETACHED_PROCESS).
    let mut command = Command::new(exe);
    command
        .arg("serve")
        .arg("--mcp")
        .arg("--path")
        .arg(root)
        .env(CODEGRAPH_DAEMON_INTERNAL, "1")
        .env_remove(CODEGRAPH_MCP_AUTO_INIT)
        .stdin(Stdio::null())
        .stdout(log_target(&log_path))
        .stderr(log_target(&log_path));
    if no_watch {
        command.env(CODEGRAPH_NO_WATCH, "1");
    }
    if skip_startup_catch_up {
        command.env(CODEGRAPH_SKIP_STARTUP_CATCHUP, "1");
    }

    detach(&mut command);
    Ok(command)
}

/// Start the build of an MCP session's automatic initialization: `exe init
/// <project>` with [`CODEGRAPH_AUTO_INIT_INTERNAL`]`=1` and `identity`, the
/// project identity of the folder the session checked, in
/// [`CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY`], detached from the session like a
/// daemon ([`detach`]), so a host that ends the session or its process group
/// does not stop the build. It inherits the session's environment,
/// `CODEGRAPH_DIR` included, so it resolves the same index; the switch itself
/// is removed. Every standard stream is the null device: the session's stdout
/// carries only its protocol, and nothing here creates a file. The caller
/// waits for the returned child, which also reaps it.
pub fn spawn_detached_auto_init(
    exe: &Path,
    project: &Path,
    identity: &str,
) -> std::io::Result<Child> {
    auto_init_command(exe, project, identity).spawn()
}

fn auto_init_command(exe: &Path, project: &Path, identity: &str) -> Command {
    // console-window-guard: `detach` starts it with no console (DETACHED_PROCESS).
    let mut command = Command::new(exe);
    command
        .arg("init")
        .arg(project)
        .env(CODEGRAPH_AUTO_INIT_INTERNAL, "1")
        .env(CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY, identity)
        .env_remove(CODEGRAPH_MCP_AUTO_INIT)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut command);
    command
}

/// Open a project-local append target only when its parent is already a directory.
/// Falling back to the null sink keeps a failed background start from creating a
/// lockless index root merely to hold diagnostics. The log lives in the index
/// directory, which a repository can populate, so it is appended to only as a
/// regular file: a link, FIFO or anything else there is left alone and the
/// daemon's output goes to the null sink instead.
fn log_target(path: &Path) -> Stdio {
    if !path.parent().is_some_and(Path::is_dir) {
        return Stdio::null();
    }
    match open_append_regular(path) {
        Ok(file) => Stdio::from(file),
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "cannot append to the daemon log; discarding the daemon's output"
            );
            Stdio::null()
        }
    }
}

/// Spawn a detached background HTTP MCP server by re-invoking `exe serve --http
/// --http-addr <addr> [--path <project>]` with `CODEGRAPH_HTTP_DETACH_INTERNAL=1`
/// so the child runs the foreground serve path and does NOT re-detach. Stdout
/// and stderr are appended to `log_file`; the child is detached from this
/// process group (shared [`detach`] primitive) and a reaper thread waits on it.
/// Returns the child pid so the parent can write the registry entry.
pub fn spawn_detached_http(
    exe: &Path,
    addr: &str,
    project: Option<&Path>,
    log_file: &Path,
) -> Result<u32> {
    // console-window-guard: `detach` starts it with no console (DETACHED_PROCESS).
    let mut command = Command::new(exe);
    command
        .arg("serve")
        .arg("--http")
        .arg("--http-addr")
        .arg(addr)
        .env(CODEGRAPH_HTTP_DETACH_INTERNAL, "1")
        .stdin(Stdio::null())
        .stdout(open_log(log_file))
        .stderr(open_log(log_file));
    if let Some(project) = project {
        command.arg("--path").arg(project);
    }

    detach(&mut command);

    let mut child = command
        .spawn()
        .with_context(|| format!("spawning detached HTTP server via {}", exe.display()))?;
    let pid = child.id();
    let _reaper = std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

fn open_log(path: &Path) -> Stdio {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_or_else(|_| Stdio::null(), Stdio::from)
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;

    // SAFETY / async-signal-safety contract: `pre_exec` runs in the forked child
    // AFTER fork() and BEFORE exec(). In that window only async-signal-safe work
    // is permitted (no heap allocation, no locks, no Rust std I/O) because the
    // child shares the parent's address space until exec and the runtime is in an
    // indeterminate state. The closure below calls EXACTLY ONE thing —
    // `setsid()`, a bare async-signal-safe syscall (rustix issues it directly,
    // no allocation) — and returns its result. Nothing else runs here.
    //
    // Why setsid: `process_group(0)` only put the daemon in a new process GROUP;
    // it stayed in the proxy's session. `setsid()` makes the daemon a SESSION
    // LEADER in a brand-new session, so terminal/session signals from the host do
    // not reach the shared daemon. Reaping is handled by `spawn_detached_daemon`'s
    // child-wait thread; setsid alone does not make a live parent stop owning the
    // child process table entry.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            Ok(())
        });
    }
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt as _;
    keep_standard_handles_out_of_children();
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}

/// Make this process's three standard handles uninheritable, for good, before
/// a detached child is created.
///
/// std creates every child with handle inheritance on, so the child receives
/// each inheritable handle of this process. A host that starts a session with
/// pipes for its standard streams makes them inheritable, and a detached child
/// that inherited them kept the host's pipes open until it exited: the host saw
/// no EOF when the session exited. Clearing the flag does not change what any
/// child gets as its own standard streams: std hands a child duplicates made
/// inheritable for that one spawn and never reads the flag of the originals.
/// So the flag is never restored (restoring it would let a spawn on another
/// thread inherit the pipes again). libuv's `uv_disable_stdio_inheritance` does
/// the same for the standard handles (it also clears the CRT descriptors passed
/// in `lpReserved2`). A failure leaves the handle as it was.
#[cfg(windows)]
fn keep_standard_handles_out_of_children() {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // std reports a missing standard handle as null.
        if handle.is_null() {
            continue;
        }
        // SAFETY: `handle` is one of this process's standard handles; only its
        // inherit flag changes.
        unsafe {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
        }
    }
}

#[cfg(test)]
mod command_tests {
    //! What the detached children are started with, read back from each
    //! `Command` before it would run (every platform).

    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::{
        CODEGRAPH_AUTO_INIT_INTERNAL, CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY,
        CODEGRAPH_MCP_AUTO_INIT, CODEGRAPH_SKIP_STARTUP_CATCHUP, auto_init_command, daemon_command,
    };
    use crate::CODEGRAPH_DAEMON_INTERNAL;

    /// What `command` does with the variable `name`: `None` when it leaves it
    /// as inherited, `Some(None)` when it removes it, `Some(Some(value))` when
    /// it sets it.
    fn env_of<'a>(command: &'a Command, name: &str) -> Option<Option<&'a OsStr>> {
        command
            .get_envs()
            .find(|(key, _)| *key == OsStr::new(name))
            .map(|(_, value)| value)
    }

    fn project(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "codegraph-spawn-command-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn a_daemon_never_inherits_the_automatic_initialization_switch() {
        let root = project("daemon");
        for skip_startup_catch_up in [false, true] {
            let command =
                daemon_command(Path::new("codegraph"), &root, true, skip_startup_catch_up)
                    .expect("build the daemon command");
            assert_eq!(
                env_of(&command, CODEGRAPH_MCP_AUTO_INIT),
                Some(None),
                "the daemon command must remove {CODEGRAPH_MCP_AUTO_INIT}"
            );
            assert_eq!(
                env_of(&command, CODEGRAPH_DAEMON_INTERNAL),
                Some(Some(OsStr::new("1")))
            );
            assert_eq!(
                env_of(&command, CODEGRAPH_SKIP_STARTUP_CATCHUP),
                skip_startup_catch_up.then_some(Some(OsStr::new("1")))
            );
        }
        assert!(
            !root.join(".codegraph").exists(),
            "building the command creates no index root"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn automatic_initialization_runs_init_of_the_project_with_only_its_marker_added() {
        let project = Path::new("/work/repo");
        let identity = "0123456789abcdef".repeat(4);
        let command = auto_init_command(Path::new("codegraph"), project, &identity);
        assert_eq!(command.get_program(), OsStr::new("codegraph"));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [OsStr::new("init"), project.as_os_str()]
        );
        assert_eq!(
            env_of(&command, CODEGRAPH_AUTO_INIT_INTERNAL),
            Some(Some(OsStr::new("1")))
        );
        // The folder the session checked, which is all the build may index.
        assert_eq!(
            env_of(&command, CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY),
            Some(Some(OsStr::new(&identity)))
        );
        assert_eq!(env_of(&command, CODEGRAPH_MCP_AUTO_INIT), Some(None));
        // Everything else, `CODEGRAPH_DIR` included, is inherited.
        assert_eq!(env_of(&command, "CODEGRAPH_DIR"), None);
        assert_eq!(
            command.get_envs().count(),
            3,
            "only the marker, the checked folder and the switch"
        );
        assert_eq!(command.get_current_dir(), None);
    }

    /// Set only in the copy of this test binary that the test below starts.
    #[cfg(windows)]
    const STANDARD_HANDLES_CHILD: &str = "CODEGRAPH_TEST_STANDARD_HANDLES_CHILD";
    /// The copy's exit codes, off 0, 1 and 101 so a normal exit or a panic is
    /// never read as an outcome: no standard handle is inheritable once both
    /// commands are built; some still are; some were not inheritable before.
    #[cfg(windows)]
    const HANDLES_UNINHERITABLE: i32 = 70;
    #[cfg(windows)]
    const HANDLES_STILL_INHERITABLE: i32 = 71;
    #[cfg(windows)]
    const HANDLES_NOT_INHERITABLE_BEFORE: i32 = 72;

    /// Each of this process's standard handles with whether a process it
    /// creates would inherit it (`None`: no handle, or its flags unreadable).
    #[cfg(windows)]
    fn standard_handle_inheritance() -> [(&'static str, Option<bool>); 3] {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};

        let inheritable = |handle: std::os::windows::io::RawHandle| {
            if handle.is_null() {
                return None;
            }
            let mut flags = 0_u32;
            // SAFETY: `handle` is one of this process's standard handles and
            // `flags` a local the call writes; nothing is changed.
            let read = unsafe { GetHandleInformation(handle, &mut flags) };
            (read != 0).then_some(flags & HANDLE_FLAG_INHERIT != 0)
        };
        [
            ("stdin", inheritable(std::io::stdin().as_raw_handle())),
            ("stdout", inheritable(std::io::stdout().as_raw_handle())),
            ("stderr", inheritable(std::io::stderr().as_raw_handle())),
        ]
    }

    /// In the copy: build the daemon's and the automatic initialization's
    /// commands, as a session does before it starts either, and exit with
    /// what that left of its own standard handles' inherit flags.
    #[cfg(windows)]
    fn report_standard_handles_after_building_detached_commands() -> ! {
        let before = standard_handle_inheritance();
        if before
            .iter()
            .any(|(_, inheritable)| *inheritable != Some(true))
        {
            eprintln!("standard handles before any command was built: {before:?}");
            std::process::exit(HANDLES_NOT_INHERITABLE_BEFORE);
        }
        let root = project("handles");
        let daemon = daemon_command(Path::new("codegraph"), &root, false, false)
            .expect("build the daemon command");
        let init = auto_init_command(Path::new("codegraph"), &root, "identity");
        let after = standard_handle_inheritance();
        drop((daemon, init));
        let _ = std::fs::remove_dir_all(&root);
        let still = after
            .iter()
            .filter(|(_, inheritable)| *inheritable != Some(false))
            .collect::<Vec<_>>();
        if still.is_empty() {
            std::process::exit(HANDLES_UNINHERITABLE);
        }
        eprintln!(
            "after building the daemon and automatic initialization commands these standard \
             handles are still inheritable (or unreadable): {still:?}"
        );
        std::process::exit(HANDLES_STILL_INHERITABLE);
    }

    /// A host gives a session pipes for its standard streams, inheritable,
    /// and a process the session creates inherits every inheritable handle
    /// of the session. Once a detached command is built, the session's own
    /// standard handles are no longer inheritable, so a detached child holds
    /// none of the host's pipes. Read in a copy of this test binary started
    /// with three pipes, so this process's handles are left alone.
    #[cfg(windows)]
    #[test]
    fn building_a_detached_command_leaves_this_process_standard_handles_uninheritable() {
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        const NAME: &str = "spawn::command_tests::building_a_detached_command_leaves_this_process_standard_handles_uninheritable";

        /// Read while the copy runs: a pipe nobody reads can stop it.
        fn drain(mut pipe: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<String> {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = pipe.read_to_string(&mut text);
                text
            })
        }

        if std::env::var_os(STANDARD_HANDLES_CHILD).is_some() {
            report_standard_handles_after_building_detached_commands();
        }

        // console-window-guard: test-only; a copy of this test binary.
        let mut child = Command::new(std::env::current_exe().expect("locate this test binary"))
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(STANDARD_HANDLES_CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start a copy of this test binary");
        let stdin = child.stdin.take();
        let stdout = drain(child.stdout.take().expect("piped stdout"));
        let stderr = drain(child.stderr.take().expect("piped stderr"));
        let deadline = Instant::now() + Duration::from_secs(120);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll the copy") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the copy of this test binary did not exit within 120 s");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        drop(stdin);
        let stdout = stdout.join().unwrap_or_default();
        let stderr = stderr.join().unwrap_or_default();
        assert_eq!(
            status.code(),
            Some(HANDLES_UNINHERITABLE),
            "the copy reports {HANDLES_STILL_INHERITABLE} when a standard handle is still \
             inheritable after a detached command is built, {HANDLES_NOT_INHERITABLE_BEFORE} \
             when one was not inheritable to begin with; stderr:\n{stderr}\nstdout:\n{stdout}"
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use super::spawn_detached_daemon;

    fn temp_root(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "codegraph-spawn-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    /// `spawn::tests` count this process's zombie children, so they run one at
    /// a time: a sibling test's short-lived child would otherwise be counted.
    fn serial() -> MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A `true` executable: `/bin/true` (Linux), `/usr/bin/true` (macOS has no
    /// `/bin/true`), else the first one on `PATH`.
    fn true_exe() -> PathBuf {
        let on_path = std::env::var_os("PATH")
            .map(|path| {
                std::env::split_paths(&path)
                    .map(|dir| dir.join("true"))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        [PathBuf::from("/bin/true"), PathBuf::from("/usr/bin/true")]
            .into_iter()
            .chain(on_path)
            .find(|candidate| candidate.is_file())
            .expect("a `true` executable is required for these Unix lifecycle tests")
    }

    #[cfg(target_os = "linux")]
    fn zombie_children_of_current_process() -> usize {
        zombie_children_from_proc()
    }

    #[cfg(not(target_os = "linux"))]
    fn zombie_children_of_current_process() -> usize {
        zombie_children_from_ps()
    }

    /// Zombie children of this process from `/proc`. An unreadable `/proc` is a
    /// failure: counting nothing would make every reap assertion vacuous.
    #[cfg(target_os = "linux")]
    fn zombie_children_from_proc() -> usize {
        let parent_pid = std::process::id();
        let entries = fs::read_dir("/proc").expect("read /proc to count zombie children");

        entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_string_lossy().parse::<u32>().ok())
            .filter_map(|pid| fs::read_to_string(format!("/proc/{pid}/stat")).ok())
            .filter(|stat| {
                let Some((_, rest)) = stat.rsplit_once(')') else {
                    return false;
                };
                let mut fields = rest.split_whitespace();
                let state = fields.next();
                let ppid = fields.next().and_then(|raw| raw.parse::<u32>().ok());
                state == Some("Z") && ppid == Some(parent_pid)
            })
            .count()
    }

    /// Zombie children of this process from `ps` (Unix without `/proc`): a
    /// line whose ppid is this process and whose state starts with `Z`. A `ps`
    /// that cannot run is a failure, for the same reason as above.
    fn zombie_children_from_ps() -> usize {
        let parent_pid = std::process::id();
        // console-window-guard: test-only; this module is cfg(all(test, unix)).
        let output = Command::new("ps")
            .args(["-A", "-o", "ppid=,stat="])
            .output()
            .expect("run `ps` to count zombie children");
        assert!(
            output.status.success(),
            "`ps -A -o ppid=,stat=` failed: {output:?}"
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| {
                let mut fields = line.split_whitespace();
                let ppid = fields.next().and_then(|raw| raw.parse::<u32>().ok());
                let state = fields.next();
                ppid == Some(parent_pid) && state.is_some_and(|state| state.starts_with('Z'))
            })
            .count()
    }

    fn eventually_no_zombie_children(timeout: Duration) -> bool {
        eventually_zero(zombie_children_of_current_process, timeout)
    }

    fn eventually_zero(count: fn() -> usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if count() == 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        count() == 0
    }

    #[test]
    fn spawn_detached_daemon_reaps_exited_child() {
        let _serial = serial();
        let exe = &true_exe();
        let root = temp_root("reap-exited-child");

        spawn_detached_daemon(exe, &root, false).expect("spawn short-lived daemon command");

        assert!(
            eventually_no_zombie_children(Duration::from_secs(1)),
            "spawn_detached_daemon must reap an exited child instead of leaving a zombie"
        );

        let _ = fs::remove_dir_all(root);
    }

    /// The build of an automatic initialization leads a session of its own,
    /// so a host that ends the MCP session's process group or terminal does
    /// not stop it.
    #[test]
    fn spawn_detached_auto_init_runs_the_build_in_a_session_of_its_own() {
        let _serial = serial();
        let dir = temp_root("auto-init-session");
        // `sh init <project>` reads `init` as a script: nothing new is
        // executed, and `exec` leaves one process to stop.
        fs::write(dir.join("init"), "exec sleep 30\n").unwrap();
        let mut command = super::auto_init_command(Path::new("/bin/sh"), &dir, "identity");
        command.current_dir(&dir);
        let mut child = command.spawn().expect("spawn the stand-in build");
        let pid = rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap())
            .expect("a child pid is positive");
        let session = rustix::process::getsid(Some(pid));
        let _ = child.kill();
        let waited = child.wait();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(
            session.ok(),
            Some(pid),
            "the build must lead a session of its own"
        );
        assert!(waited.is_ok(), "the caller reaps the build: {waited:?}");
    }

    #[test]
    fn lockless_root_recovery_spawn_does_not_create_absent_index_root() {
        let _serial = serial();
        let exe = &true_exe();
        let project = temp_root("lockless-absent-root");
        let log = crate::paths::daemon_log_path(&project).expect("resolve daemon log");
        let index_root = log.parent().expect("daemon log has an index root");
        assert!(!index_root.exists());

        spawn_detached_daemon(exe, &project, false).expect("spawn short-lived daemon command");

        assert!(project.is_dir());
        assert!(!index_root.exists());
        assert!(!log.exists());
        assert!(
            eventually_no_zombie_children(Duration::from_secs(1)),
            "spawn_detached_daemon must reap the absent-root control child"
        );
        let _ = fs::remove_dir_all(project);
    }

    #[test]
    fn lockless_root_recovery_spawn_keeps_existing_index_root_log() {
        let _serial = serial();
        let exe = &true_exe();
        let project = temp_root("lockless-existing-root");
        let log = crate::paths::daemon_log_path(&project).expect("resolve daemon log");
        let index_root = log.parent().expect("daemon log has an index root");
        fs::create_dir(index_root).expect("create existing index root");

        spawn_detached_daemon(exe, &project, false).expect("spawn short-lived daemon command");

        assert!(fs::metadata(&log).is_ok_and(|metadata| metadata.is_file()));
        assert!(
            eventually_no_zombie_children(Duration::from_secs(1)),
            "spawn_detached_daemon must reap the existing-root control child"
        );
        let _ = fs::remove_dir_all(project);
    }

    #[test]
    fn spawn_detached_http_returns_pid_and_reaps_child() {
        let _serial = serial();
        let exe = &true_exe();
        let root = temp_root("http-reap");
        let log = root.join("http.log");

        let pid = super::spawn_detached_http(exe, "127.0.0.1:0", Some(&root), &log)
            .expect("spawn short-lived http command");
        assert!(pid > 0, "spawn_detached_http must return the child pid");

        assert!(
            eventually_no_zombie_children(Duration::from_secs(1)),
            "spawn_detached_http must reap an exited child instead of leaving a zombie"
        );

        let _ = fs::remove_dir_all(root);
    }

    /// The zombie counter the reap assertions rely on sees a real zombie: an
    /// exited, unreaped `true` child is counted, and once it is reaped the count
    /// returns to zero. On Linux the `ps` counter used off Linux is checked
    /// against the same child.
    #[test]
    fn the_zombie_counter_sees_an_unreaped_child_until_it_is_reaped() {
        let _serial = serial();
        // console-window-guard: test-only; this module is cfg(all(test, unix)).
        let mut child = Command::new(true_exe()).spawn().expect("spawn `true`");
        let deadline = Instant::now() + Duration::from_secs(5);
        while zombie_children_of_current_process() == 0 {
            assert!(
                Instant::now() < deadline,
                "an exited, unreaped child must be counted as a zombie"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        #[cfg(target_os = "linux")]
        assert!(
            zombie_children_from_ps() >= 1,
            "the `ps` counter must see the zombie child as well"
        );

        child.wait().expect("reap `true`");
        assert!(
            eventually_no_zombie_children(Duration::from_secs(1)),
            "a reaped child is no longer counted"
        );
        #[cfg(target_os = "linux")]
        assert!(
            eventually_zero(zombie_children_from_ps, Duration::from_secs(1)),
            "nor by the `ps` counter"
        );
    }
}
