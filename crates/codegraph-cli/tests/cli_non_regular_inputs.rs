//! Project inputs and index state that are not regular files, end to end.
//!
//! A cloned or pulled repository decides what the files CodeGraph reads are: a
//! FIFO, a link to `/dev/stdin` or `/dev/zero`, a link to a `/proc` file that
//! never ends, or, after indexing, a link in place of a state file under
//! `.codegraph/`. Each scenario runs the built binary in a child process with
//! a 2 GiB address-space cap and a deadline, and measures that child alone.
//!
//! - `init` with such an input finishes, exits 0, stays under 200 MiB, and
//!   builds the same nodes and edges as the project without that file; the
//!   project `config.toml` in such a form is an error that says so.
//! - `sync` and `status` after such a replacement finish the same way.
//! - A direct MCP session answers and exits at the end of its input.
//! - `daemon.pid`, `config.toml` or `writer.pid` replaced by a link after
//!   indexing hangs no command and no session; a `daemon.pid` link settles
//!   back to a regular record, never leads a session to another project's
//!   daemon, and is removed by `unlock`; a `writer.pid` link is replaced by a
//!   regular file, while a `writer.pid` directory stops a direct session with
//!   an error naming it.
//!
//! `/dev/zero` and `/proc` cases run in the child only, and only on Linux,
//! where the address-space cap holds: in the test process, or without the
//! cap, an unbounded read would allocate without limit.

#![cfg(unix)]

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use codegraph_bench::oracle::{CanonicalRow, canonicalize_db};
use codegraph_core::IndexPaths;
use serde_json::{Value, json};

/// Upper bound for one command; a run past it is killed and fails its test.
const COMMAND_LIMIT: Duration = Duration::from_secs(20);
/// Address-space cap of every child, so an unbounded read fails there instead
/// of exhausting the host.
const ADDRESS_SPACE_CAP: libc::rlim_t = 2 << 30;
/// Peak resident set a command may reach. A tiny project stays far below it,
/// and an unbounded read of `/dev/zero` under the cap far above (about 1 GiB).
const PEAK_RSS_LIMIT_KIB: u64 = 200 * 1024;
/// Upper bound for an MCP answer, and for a session to exit at end of input.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
/// Upper bound for a command that stops at a project `config.toml` which is
/// not a regular file.
const ERROR_WITHIN: Duration = Duration::from_secs(5);
/// CPU time one process under a project may use in a state-file scenario. A
/// daemon that spins on a `daemon.pid` it cannot clear passes it in seconds.
const CPU_LIMIT: Duration = Duration::from_secs(5);
/// Upper bound for a project's `daemon.pid` to settle after a session ended.
const SETTLE_WITHIN: Duration = Duration::from_secs(10);
/// Upper bound for a project's daemon to publish its record and answer on its
/// socket.
const DAEMON_WITHIN: Duration = Duration::from_secs(20);
/// Interval of every bounded wait on a project's daemon or its record.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// A fresh scratch directory under the system temp dir. Its path is short, so
/// a project's in-root socket path stays under the `AF_UNIX` limit. Dropping
/// it kills whatever the test left running under it, then removes it.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "cg-nr-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    let path = path.canonicalize().expect("canonical scratch path");
                    fs::create_dir(path.join("home")).expect("create scratch home");
                    return Self(path);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create {}: {error}", path.display()),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// A new, empty project directory `name` in the scratch directory.
    fn project(&self, name: &str) -> PathBuf {
        let project = self.0.join(name);
        fs::create_dir(&project).expect("create project directory");
        project
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        kill_processes_under(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The built binary with an environment isolated under `scratch`: no
/// inherited index directory or config override, its own home and MCP
/// registry, and glibc's allocator held to two arenas, so the address-space
/// cap bounds reads rather than per-thread arena reservations (other
/// allocators ignore the variable).
fn codegraph(scratch: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
    command
        .env_remove("CODEGRAPH_DIR")
        .env_remove("APP_CONFIG")
        .env_remove("CODEGRAPH_NO_DAEMON")
        .env_remove("CODEGRAPH_NO_WATCH")
        .env("HOME", scratch.join("home"))
        .env("CODEGRAPH_MCP_REGISTRY_DIR", scratch.join("mcp-registry"))
        .env("MALLOC_ARENA_MAX", "2");
    cap_address_space(&mut command);
    command
}

/// [`codegraph`] running `args` with the daemon and the watcher off, as a
/// one-shot command does.
fn command(scratch: &Path, args: &[&str]) -> Command {
    let mut command = codegraph(scratch);
    command
        .args(args)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1");
    command
}

fn path_arg(path: &Path) -> &str {
    path.to_str().expect("scratch paths are UTF-8")
}

/// Lower the child's address-space soft limit to [`ADDRESS_SPACE_CAP`].
fn cap_address_space(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: the closure runs in the forked child before exec and calls only
    // getrlimit and setrlimit, which are async-signal-safe, on its own stack.
    unsafe {
        command.pre_exec(|| {
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_AS, &mut limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            limit.rlim_cur = limit.rlim_max.min(ADDRESS_SPACE_CAP);
            if libc::setrlimit(libc::RLIMIT_AS, &limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// How a child's stdin is connected.
#[derive(Clone, Copy, Debug)]
enum Input {
    Null,
    /// A pipe the test holds open and never writes, so a read of `/dev/stdin`
    /// waits on it, as it would on a terminal.
    Silent,
}

/// One child run, measured on its own.
struct Run {
    what: String,
    /// The exit code; `None` when a signal ended the child.
    code: Option<i32>,
    /// The test killed the child at [`COMMAND_LIMIT`].
    killed: bool,
    peak_rss_kib: u64,
    elapsed: Duration,
    stdout: String,
    stderr: String,
}

impl Run {
    #[track_caller]
    fn assert_bounded(&self) {
        assert!(
            !self.killed,
            "{}: still running after {COMMAND_LIMIT:?}\n{self}",
            self.what
        );
        assert!(
            self.peak_rss_kib < PEAK_RSS_LIMIT_KIB,
            "{}: peak RSS {} KiB, limit {PEAK_RSS_LIMIT_KIB} KiB\n{self}",
            self.what,
            self.peak_rss_kib
        );
    }

    #[track_caller]
    fn assert_success(&self) {
        self.assert_bounded();
        assert_eq!(self.code, Some(0), "{} failed\n{self}", self.what);
    }

    /// Exit 1 with a message saying `path` is not a regular file.
    #[track_caller]
    fn assert_not_regular_error(&self, path: &Path) {
        self.assert_bounded();
        assert_eq!(self.code, Some(1), "{} must fail\n{self}", self.what);
        assert!(
            self.stderr.contains("not a regular file")
                && self.stderr.contains(&path.display().to_string()),
            "{}: the error must say {} is not a regular file\n{self}",
            self.what,
            path.display()
        );
    }
}

impl std::fmt::Display for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "exit code {:?}, killed {}, peak RSS {} KiB, {:?}\n--- stdout\n{}\n--- stderr\n{}",
            self.code, self.killed, self.peak_rss_kib, self.elapsed, self.stdout, self.stderr
        )
    }
}

/// Run `command` to completion, killing it at [`COMMAND_LIMIT`]. Output goes
/// to files in `scratch`, so a full pipe never stalls the child.
fn run(mut command: Command, input: Input, scratch: &Path, what: &str) -> Run {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let stdout_path = scratch.join(format!("run-{serial}.stdout"));
    let stderr_path = scratch.join(format!("run-{serial}.stderr"));
    command
        .stdout(fs::File::create(&stdout_path).expect("create stdout file"))
        .stderr(fs::File::create(&stderr_path).expect("create stderr file"));
    let silent = match input {
        Input::Null => {
            command.stdin(Stdio::null());
            None
        }
        Input::Silent => {
            let (reader, writer) = io::pipe().expect("create stdin pipe");
            command.stdin(reader);
            Some(writer)
        }
    };
    let started = Instant::now();
    let child = command
        .spawn()
        .unwrap_or_else(|error| panic!("{what}: spawn: {error}"));
    let (code, killed, peak_rss_kib) = wait_measured(child, what);
    let elapsed = started.elapsed();
    drop(silent);
    Run {
        what: what.to_string(),
        code,
        killed,
        peak_rss_kib,
        elapsed,
        stdout: fs::read_to_string(&stdout_path).unwrap_or_default(),
        stderr: fs::read_to_string(&stderr_path).unwrap_or_default(),
    }
}

/// Reap `child` with `wait4`, killing it at [`COMMAND_LIMIT`]. On Linux the
/// peak RSS is the child's own `VmHWM`, polled while it runs: `wait4`'s
/// `ru_maxrss` also counts the test process it was forked from. Other hosts
/// report `ru_maxrss`.
fn wait_measured(child: Child, what: &str) -> (Option<i32>, bool, u64) {
    let pid = libc::pid_t::try_from(child.id()).expect("pid fits pid_t");
    let deadline = Instant::now() + COMMAND_LIMIT;
    let mut status: libc::c_int = 0;
    // SAFETY: `rusage` is a plain C struct of integers; all-zero is valid and
    // `wait4` overwrites it when it reaps the child.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let mut killed = false;
    let mut polled_kib = 0;
    loop {
        if let Some(kib) = vm_hwm_kib(child.id()) {
            polled_kib = polled_kib.max(kib);
        }
        // SAFETY: `pid` is this process's own child, reaped only here (the std
        // handle is dropped without waiting); both pointers are valid.
        let reaped = unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut usage) };
        if reaped == pid {
            break;
        }
        if reaped == -1 {
            let error = io::Error::last_os_error();
            assert_eq!(
                error.kind(),
                io::ErrorKind::Interrupted,
                "{what}: wait4: {error}"
            );
            continue;
        }
        if !killed && Instant::now() >= deadline {
            // SAFETY: the child is not reaped yet, so `pid` still names it.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            killed = true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(child);
    let code = libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
    let peak = if cfg!(target_os = "linux") {
        polled_kib
    } else {
        max_rss_kib(&usage)
    };
    (code, killed, peak)
}

/// `VmHWM` of a running process, in KiB; `None` off Linux or once it exited.
fn vm_hwm_kib(pid: u32) -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// `ru_maxrss` in KiB: macOS reports bytes, the other Unix hosts KiB.
fn max_rss_kib(usage: &libc::rusage) -> u64 {
    let raw = u64::try_from(usage.ru_maxrss).unwrap_or(0);
    if cfg!(target_os = "macos") {
        raw / 1024
    } else {
        raw
    }
}

/// The pids of the processes, other than this one, with a command-line
/// argument that is `dir` or a path under it. Whole components only:
/// `/tmp/cg-nr-1-1` does not match `/tmp/cg-nr-1-10/p`, so one test never
/// reaches another test's processes. Linux only (`/proc`); empty elsewhere.
fn processes_under(dir: &Path) -> Vec<u32> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let dir = dir.as_os_str().as_encoded_bytes();
    let names_dir = |argument: &[u8]| {
        argument
            .strip_prefix(dir)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
    };
    let own = std::process::id();
    entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != own)
        .filter(|pid| {
            fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|cmdline| cmdline.split(|&byte| byte == 0).any(names_dir))
        })
        .collect()
}

/// Kill every process [`processes_under`] finds for `dir`: the daemons and
/// sessions a failed test left behind there.
fn kill_processes_under(dir: &Path) {
    for pid in processes_under(dir) {
        if let Ok(pid) = libc::pid_t::try_from(pid) {
            // SAFETY: kill(2) with a pid read from /proc; the worst case is a
            // signal to a process that exited meanwhile, which fails harmlessly.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// CPU time a process has used, from `/proc/<pid>/stat` (Linux).
fn cpu_time(pid: u32) -> Option<Duration> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is in parentheses and may hold spaces; the fields
    // after its closing parenthesis start at field 3 (state).
    let rest = &stat[stat.rfind(')')? + 2..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let ticks = u64::try_from(ticks).ok().filter(|&ticks| ticks > 0)?;
    Some(Duration::from_millis((utime + stime) * 1000 / ticks))
}

/// Watches the CPU time of every process under one directory (Linux).
struct CpuWatch {
    dir: PathBuf,
    peak: Duration,
    peak_pid: Option<u32>,
}

impl CpuWatch {
    fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            peak: Duration::ZERO,
            peak_pid: None,
        }
    }

    fn sample(&mut self) {
        for pid in processes_under(&self.dir) {
            if let Some(used) = cpu_time(pid)
                && used > self.peak
            {
                self.peak = used;
                self.peak_pid = Some(pid);
            }
        }
    }

    /// The busiest process seen so far, for a failure message.
    fn describe(&self) -> String {
        match self.peak_pid {
            Some(pid) => format!(
                "the busiest process under {} ({pid}) used {:?} of CPU time",
                self.dir.display(),
                self.peak
            ),
            None => format!("no CPU time was measured under {}", self.dir.display()),
        }
    }

    /// No process under the directory used more than `limit` of CPU time.
    #[track_caller]
    fn assert_below(&self, limit: Duration, when: &str) {
        assert!(
            self.peak <= limit,
            "{when}: {} (limit {limit:?})",
            self.describe()
        );
    }
}

/// What a test puts at one project path in place of a regular file.
#[derive(Clone, Copy, Debug)]
enum Special {
    Fifo,
    Link(&'static str),
    /// A link to [`DANGLING_TARGET`], a sibling name that does not exist.
    Dangling,
}

/// The target of a [`Special::Dangling`] link, relative to its directory.
const DANGLING_TARGET: &str = "does-not-exist";

impl std::fmt::Display for Special {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fifo => f.write_str("as a FIFO"),
            Self::Link(target) => write!(f, "linked to {target}"),
            Self::Dangling => f.write_str("as a dangling link"),
        }
    }
}

/// Put `special` at `project/relative`, replacing whatever is there.
fn place(project: &Path, relative: &str, special: Special) -> PathBuf {
    let path = project.join(relative);
    fs::create_dir_all(path.parent().expect("special path has a parent")).unwrap();
    let _ = fs::remove_file(&path);
    match special {
        Special::Fifo => {
            let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
                .expect("no NUL in a scratch path");
            // SAFETY: `name` is a valid NUL-terminated path for the call.
            let made = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
            assert_eq!(
                made,
                0,
                "mkfifo {}: {}",
                path.display(),
                io::Error::last_os_error()
            );
        }
        Special::Link(target) => std::os::unix::fs::symlink(target, &path).unwrap(),
        Special::Dangling => std::os::unix::fs::symlink(DANGLING_TARGET, &path).unwrap(),
    }
    path
}

/// The canonical nodes and edges of `project`'s index, read from a copy of
/// its database so that no SQLite sidecar is left beside the original.
fn graph(project: &Path, scratch: &Path) -> (Vec<CanonicalRow>, Vec<CanonicalRow>) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let db = IndexPaths::resolve(project, None)
        .expect("resolve index paths")
        .current_db();
    let mut wal = db.clone().into_os_string();
    wal.push("-wal");
    let wal_len = fs::metadata(&wal)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    assert_eq!(
        wal_len,
        0,
        "{} has a non-empty write-ahead log; a copy of the database would miss rows",
        db.display()
    );
    let copy = scratch.join(format!("graph-{}.db", NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::copy(&db, &copy).expect("copy the index database");
    let canonical = canonicalize_db(&copy).expect("canonicalize the index database");
    (canonical.nodes, canonical.edges)
}

/// `subject` indexed the same nodes and edges as `control`.
#[track_caller]
fn assert_same_graph(subject: &Path, control: &Path, scratch: &Path, what: &str) {
    let (nodes, edges) = graph(subject, scratch);
    let (control_nodes, control_edges) = graph(control, scratch);
    assert!(
        !control_nodes.is_empty(),
        "precondition: the control indexed nodes"
    );
    assert_eq!(
        nodes, control_nodes,
        "{what}: the nodes differ from the control project"
    );
    assert_eq!(
        edges, control_edges,
        "{what}: the edges differ from the control project"
    );
}

/// A project directory `p` under `scratch/<parent>`, so two projects compared
/// with each other carry the same name.
fn project_in(scratch: &Scratch, parent: &str) -> PathBuf {
    let project = scratch.project(parent).join("p");
    fs::create_dir(&project).expect("create project");
    project
}

fn write(project: &Path, relative: &str, contents: &str) {
    let path = project.join(relative);
    fs::create_dir_all(path.parent().expect("fixture path has a parent")).unwrap();
    fs::write(path, contents).unwrap();
}

fn typescript(project: &Path) {
    write(
        project,
        "a.ts",
        "export function alpha(): number { return 1; }\n",
    );
}

fn typescript_workspace(project: &Path) {
    typescript(project);
    write(
        project,
        "package.json",
        r#"{ "name": "root", "workspaces": ["packages/*"] }"#,
    );
    write(project, "packages/x/index.ts", "export const x = 1;\n");
}

#[cfg(target_os = "linux")]
fn typescript_alias_import(project: &Path) {
    write(
        project,
        "a.ts",
        "import { b } from \"@/b\";\nexport const a = b;\n",
    );
    write(project, "b.ts", "export const b = 1;\n");
}

#[cfg(target_os = "linux")]
fn go_module(project: &Path) {
    write(project, "main.go", "package main\n\nfunc main() {}\n");
}

fn go_nested_module(project: &Path) {
    write(project, "svc/main.go", "package main\n\nfunc main() {}\n");
}

fn godot_project(project: &Path) {
    write(project, "a.gd", "extends Node\nfunc _ready():\n    pass\n");
    write(
        project,
        "project.godot",
        "config_version=5\n\n[application]\nrun/main_scene=\"uid://cnonregular1\"\n",
    );
}

/// `init` of `layout` with `special` at `relative` finishes within the limit,
/// exits 0, stays under the peak-RSS limit, and indexes the same nodes and
/// edges as `layout` alone: the special file reads as absent.
#[track_caller]
fn assert_init_reads_as_absent(layout: fn(&Path), relative: &str, special: Special, input: Input) {
    let scratch = Scratch::new();
    let control = project_in(&scratch, "control");
    layout(&control);
    let init = command(scratch.path(), &["init", path_arg(&control)]);
    run(
        init,
        Input::Null,
        scratch.path(),
        "init of the control project",
    )
    .assert_success();

    let subject = project_in(&scratch, "subject");
    layout(&subject);
    place(&subject, relative, special);
    let what = format!("init with {relative} {special}");
    let init = command(scratch.path(), &["init", path_arg(&subject)]);
    run(init, input, scratch.path(), &what).assert_success();
    assert_same_graph(&subject, &control, scratch.path(), &what);
}

#[test]
fn init_reads_a_fifo_package_json_as_absent() {
    assert_init_reads_as_absent(typescript, "package.json", Special::Fifo, Input::Null);
}

#[test]
fn init_reads_a_fifo_pnpm_workspace_as_absent() {
    assert_init_reads_as_absent(
        typescript,
        "pnpm-workspace.yaml",
        Special::Fifo,
        Input::Null,
    );
}

#[test]
fn init_reads_a_fifo_member_package_json_as_absent() {
    assert_init_reads_as_absent(
        typescript_workspace,
        "packages/x/package.json",
        Special::Fifo,
        Input::Null,
    );
}

#[test]
fn init_reads_a_fifo_nested_go_mod_as_absent() {
    assert_init_reads_as_absent(go_nested_module, "svc/go.mod", Special::Fifo, Input::Null);
}

#[test]
fn init_reads_a_fifo_gitignore_as_absent() {
    assert_init_reads_as_absent(typescript, ".gitignore", Special::Fifo, Input::Null);
}

#[test]
fn init_reads_a_fifo_codegraph_json_as_absent() {
    assert_init_reads_as_absent(
        typescript,
        ".codegraph/codegraph.json",
        Special::Fifo,
        Input::Null,
    );
}

#[test]
fn init_reads_a_fifo_godot_scene_as_absent() {
    assert_init_reads_as_absent(godot_project, "main.tscn", Special::Fifo, Input::Null);
}

/// A `package.json` linked to `/dev/stdin` is not read from the terminal or
/// pipe `init` was started with.
#[test]
fn init_never_reads_its_stdin_through_package_json() {
    assert_init_reads_as_absent(
        typescript,
        "package.json",
        Special::Link("/dev/stdin"),
        Input::Silent,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn init_reads_a_package_json_linked_to_dev_zero_as_absent() {
    assert_init_reads_as_absent(
        typescript,
        "package.json",
        Special::Link("/dev/zero"),
        Input::Null,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn init_reads_a_go_mod_linked_to_dev_zero_as_absent() {
    assert_init_reads_as_absent(go_module, "go.mod", Special::Link("/dev/zero"), Input::Null);
}

#[cfg(target_os = "linux")]
#[test]
fn init_reads_a_gitignore_linked_to_dev_zero_as_absent() {
    assert_init_reads_as_absent(
        typescript,
        ".gitignore",
        Special::Link("/dev/zero"),
        Input::Null,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn init_reads_a_codegraph_json_linked_to_dev_zero_as_absent() {
    assert_init_reads_as_absent(
        typescript,
        ".codegraph/codegraph.json",
        Special::Link("/dev/zero"),
        Input::Null,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn init_reads_a_godot_scene_linked_to_dev_zero_as_absent() {
    assert_init_reads_as_absent(
        godot_project,
        "main.tscn",
        Special::Link("/dev/zero"),
        Input::Null,
    );
}

/// Guard: `/proc/self/pagemap` is a regular file whose size reads as 0 and
/// whose content does not end; as a `package.json` it is read within bounds,
/// and as absent.
#[cfg(target_os = "linux")]
#[test]
fn init_reads_a_package_json_linked_to_pagemap_within_bounds() {
    assert_init_reads_as_absent(
        typescript,
        "package.json",
        Special::Link("/proc/self/pagemap"),
        Input::Null,
    );
}

/// The same for a `tsconfig.json`, which a path alias makes the resolver read.
#[cfg(target_os = "linux")]
#[test]
fn init_reads_a_tsconfig_linked_to_pagemap_within_bounds() {
    assert_init_reads_as_absent(
        typescript_alias_import,
        "tsconfig.json",
        Special::Link("/proc/self/pagemap"),
        Input::Null,
    );
}

/// Guard: a source file linked to `/proc/self/pagemap` is read no further than
/// the default size limit. Only the bound is asserted; what `init` reports for
/// such a file is not this test's subject.
#[cfg(target_os = "linux")]
#[test]
fn init_reads_a_source_linked_to_pagemap_within_the_default_limit() {
    let scratch = Scratch::new();
    let project = project_in(&scratch, "subject");
    typescript(&project);
    place(&project, "big.ts", Special::Link("/proc/self/pagemap"));
    let init = command(scratch.path(), &["init", path_arg(&project)]);
    let what = "init with big.ts linked to /proc/self/pagemap";
    run(init, Input::Null, scratch.path(), what).assert_bounded();
}

/// A project `config.toml` that is not a regular file is an error naming it.
#[track_caller]
fn assert_init_reports_the_project_config(special: Special) {
    let scratch = Scratch::new();
    let project = project_in(&scratch, "subject");
    typescript(&project);
    let config = place(&project, ".codegraph/config.toml", special);
    let init = command(scratch.path(), &["init", path_arg(&project)]);
    let what = format!("init with .codegraph/config.toml {special}");
    run(init, Input::Null, scratch.path(), &what).assert_not_regular_error(&config);
}

#[test]
fn init_reports_a_fifo_project_config() {
    assert_init_reports_the_project_config(Special::Fifo);
}

#[cfg(target_os = "linux")]
#[test]
fn init_reports_a_project_config_linked_to_dev_zero() {
    assert_init_reports_the_project_config(Special::Link("/dev/zero"));
}

/// After a clean index, `relative` (first `contents`) is replaced by a FIFO:
/// `sync` and then `status` finish and exit 0, and the index holds the graph
/// of the same project without that file.
#[track_caller]
fn assert_sync_and_status_read_a_fifo_as_absent(relative: &str, contents: &str) {
    let scratch = Scratch::new();
    let control = project_in(&scratch, "control");
    typescript(&control);
    let init = command(scratch.path(), &["init", path_arg(&control)]);
    run(
        init,
        Input::Null,
        scratch.path(),
        "init of the control project",
    )
    .assert_success();

    let subject = project_in(&scratch, "subject");
    typescript(&subject);
    write(&subject, relative, contents);
    let init = command(scratch.path(), &["init", path_arg(&subject)]);
    run(
        init,
        Input::Null,
        scratch.path(),
        "init before the replacement",
    )
    .assert_success();
    place(&subject, relative, Special::Fifo);
    for args in [
        vec!["sync", path_arg(&subject)],
        vec!["status", path_arg(&subject), "--json"],
    ] {
        let what = format!("{} with {relative} replaced by a FIFO", args[0]);
        run(
            command(scratch.path(), &args),
            Input::Null,
            scratch.path(),
            &what,
        )
        .assert_success();
    }
    assert_same_graph(&subject, &control, scratch.path(), "sync with a FIFO");
}

#[test]
fn sync_and_status_read_a_fifo_gitignore_as_absent() {
    assert_sync_and_status_read_a_fifo_as_absent(".gitignore", "node_modules/\n");
}

#[test]
fn sync_and_status_read_a_fifo_package_json_as_absent() {
    assert_sync_and_status_read_a_fifo_as_absent("package.json", "{ \"name\": \"p\" }\n");
}

/// How a session reaches its index.
#[derive(Clone, Copy, Debug)]
enum Mode {
    /// `CODEGRAPH_NO_DAEMON=1`: the session serves the index itself.
    Direct,
    /// The default: a session attaches to the project's daemon, or serves
    /// directly and starts one.
    Daemon,
}

/// What a session did with one request.
#[derive(Debug)]
enum Reply {
    Answered(Value),
    /// The session closed its output first.
    Closed,
    /// Nothing within the wait.
    Silent,
}

/// A `serve --mcp` session driven over line-delimited JSON-RPC, every wait
/// bounded: a thread forwards its stdout lines, and its stderr goes to a file.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr_log: PathBuf,
    next_id: i64,
    what: String,
}

impl Session {
    fn spawn(scratch: &Path, pinned: &Path, mode: Mode, what: &str) -> Self {
        let mut command = codegraph(scratch);
        command.args(["serve", "--mcp", "--path", path_arg(pinned)]);
        Self::spawn_command(scratch, command, mode, what)
    }

    /// A session started in `cwd` without `--path`, which is pinned to no
    /// project, so a call may name another one with `projectPath`.
    fn spawn_unpinned(scratch: &Path, cwd: &Path, mode: Mode, what: &str) -> Self {
        let mut command = codegraph(scratch);
        command.args(["serve", "--mcp"]).current_dir(cwd);
        Self::spawn_command(scratch, command, mode, what)
    }

    fn spawn_command(scratch: &Path, mut command: Command, mode: Mode, what: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        match mode {
            Mode::Direct => command
                .env("CODEGRAPH_NO_DAEMON", "1")
                .env("CODEGRAPH_NO_WATCH", "1"),
            Mode::Daemon => command
                .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "60000")
                .env("CODEGRAPH_DAEMON_RETRY_MS", "200")
                .env("CODEGRAPH_DAEMON_RETRY_MAX_MS", "1000")
                .env("CODEGRAPH_WATCH_DEBOUNCE_MS", "100"),
        };
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let stderr_log = scratch.join(format!("session-{serial}.stderr"));
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&stderr_log).expect("create session stderr file"))
            .spawn()
            .unwrap_or_else(|error| panic!("{what}: spawn serve --mcp: {error}"));
        let stdout = child.stdout.take().expect("session stdout");
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            stdin: child.stdin.take(),
            child,
            lines,
            stderr_log,
            next_id: 1,
            what: what.to_string(),
        }
    }

    fn send(&mut self, message: &Value) {
        if let Some(stdin) = self.stdin.as_mut() {
            // A session that already exited fails the read that follows.
            let _ = writeln!(stdin, "{message}").and_then(|()| stdin.flush());
        }
    }

    fn reply(&mut self, id: i64, within: Duration) -> Reply {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if value.get("id").and_then(Value::as_i64) == Some(id) {
                        return Reply::Answered(value);
                    }
                }
                Err(RecvTimeoutError::Timeout) => return Reply::Silent,
                Err(RecvTimeoutError::Disconnected) => return Reply::Closed,
            }
        }
    }

    fn request(&mut self, method: &str, params: Value, within: Duration) -> Reply {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        self.reply(id, within)
    }

    fn initialize(&mut self, within: Duration) -> Reply {
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "cli-non-regular-inputs", "version": "0" }
        });
        let reply = self.request("initialize", params, within);
        if matches!(reply, Reply::Answered(_)) {
            self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        }
        reply
    }

    fn search(&mut self, query: &str, project: Option<&Path>, within: Duration) -> Reply {
        let mut arguments = json!({ "query": query });
        if let Some(project) = project {
            arguments["projectPath"] = json!(path_arg(project));
        }
        let params = json!({ "name": "codegraph_search", "arguments": arguments });
        self.request("tools/call", params, within)
    }

    /// The answer to `request`, or a failure naming what happened instead.
    #[track_caller]
    fn answered(&self, reply: Reply, request: &str) -> Value {
        match reply {
            Reply::Answered(value) => value,
            Reply::Closed => panic!(
                "{}: the session closed before answering {request}\nstderr:\n{}",
                self.what,
                self.stderr()
            ),
            Reply::Silent => panic!(
                "{}: no answer to {request} within {ANSWER_WITHIN:?}\nstderr:\n{}",
                self.what,
                self.stderr()
            ),
        }
    }

    /// End the input; whether the session exited within `within`.
    fn close(&mut self, within: Duration) -> bool {
        drop(self.stdin.take());
        self.exited_within(within)
    }

    fn exited_within(&mut self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if self.child.try_wait().expect("poll the session").is_some() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    /// The session's peak RSS so far stays under [`PEAK_RSS_LIMIT_KIB`]. Only
    /// Linux reports it, and only while the session runs.
    #[track_caller]
    fn assert_peak_rss_bounded(&self) {
        if let Some(kib) = vm_hwm_kib(self.child.id()) {
            assert!(
                kib < PEAK_RSS_LIMIT_KIB,
                "{}: peak RSS {kib} KiB, limit {PEAK_RSS_LIMIT_KIB} KiB\nstderr:\n{}",
                self.what,
                self.stderr()
            );
        }
    }

    /// The session answers `initialize` and then a search, or closes its
    /// output, but never leaves a request unanswered for [`ANSWER_WITHIN`];
    /// it reads within bounds, and exits at the end of its input. The answer
    /// itself may be an error.
    #[track_caller]
    fn assert_never_hangs(&mut self) {
        let mut request = "initialize";
        let mut reply = self.initialize(ANSWER_WITHIN);
        if matches!(reply, Reply::Answered(_)) {
            request = "codegraph_search";
            reply = self.search("alpha", None, ANSWER_WITHIN);
        }
        assert!(
            !matches!(reply, Reply::Silent),
            "{}: no answer to {request} within {ANSWER_WITHIN:?}\nstderr:\n{}",
            self.what,
            self.stderr()
        );
        self.assert_peak_rss_bounded();
        assert!(
            self.close(ANSWER_WITHIN),
            "{}: still running {ANSWER_WITHIN:?} after the end of its input\nstderr:\n{}",
            self.what,
            self.stderr()
        );
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// The text of a tool result, which must not be an error.
#[track_caller]
fn tool_text(response: &Value, what: &str) -> String {
    assert_ne!(
        response["result"]["isError"],
        json!(true),
        "{what}: the tool call failed: {response}"
    );
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// An indexed TypeScript project defining `alpha`, with a regular
/// `package.json`.
fn indexed_project(scratch: &Scratch, parent: &str) -> PathBuf {
    let project = project_in(scratch, parent);
    typescript(&project);
    write(&project, "package.json", "{ \"name\": \"p\" }\n");
    let init = command(scratch.path(), &["init", path_arg(&project)]);
    run(
        init,
        Input::Null,
        scratch.path(),
        "init before the replacement",
    )
    .assert_success();
    project
}

/// A direct session on an indexed project whose `relative` is then replaced
/// by `special` answers `initialize` and a search, and exits at the end of its
/// input.
#[track_caller]
fn assert_a_direct_session_answers(relative: &str, special: Special) {
    let scratch = Scratch::new();
    let project = indexed_project(&scratch, "subject");
    place(&project, relative, special);
    let what = format!("a direct session with {relative} {special}");
    let mut session = Session::spawn(scratch.path(), &project, Mode::Direct, &what);
    let reply = session.initialize(ANSWER_WITHIN);
    session.answered(reply, "initialize");
    let reply = session.search("alpha", None, ANSWER_WITHIN);
    let found = tool_text(&session.answered(reply, "codegraph_search"), &what);
    assert!(found.contains("alpha"), "{what}: alpha not found: {found}");
    assert!(
        session.close(ANSWER_WITHIN),
        "{what}: still running {ANSWER_WITHIN:?} after the end of its input\nstderr:\n{}",
        session.stderr()
    );
}

/// The session's own protocol input is not read through a `package.json`
/// linked to `/dev/stdin`.
#[test]
fn a_direct_session_answers_with_package_json_linked_to_its_stdin() {
    assert_a_direct_session_answers("package.json", Special::Link("/dev/stdin"));
}

#[test]
fn a_direct_session_answers_with_a_fifo_package_json() {
    assert_a_direct_session_answers("package.json", Special::Fifo);
}

#[test]
fn a_direct_session_answers_with_a_fifo_codegraph_json() {
    assert_a_direct_session_answers(".codegraph/codegraph.json", Special::Fifo);
}

/// Whether a `codegraph_search` result lists a symbol named `name`: its
/// heading is `### <name> (<kind>)`.
fn lists(text: &str, name: &str) -> bool {
    text.lines().any(|line| {
        line.strip_prefix("### ")
            .and_then(|rest| rest.split_whitespace().next())
            == Some(name)
    })
}

/// Poll `condition` every [`POLL_INTERVAL`] until it holds or `within` ends;
/// whether it held.
fn poll_until(within: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// What is at `path`, without following a link, for a failure message.
fn describe_entry(path: &Path) -> String {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => "absent".to_string(),
        Err(error) => format!("not inspectable ({error})"),
        Ok(metadata) if metadata.file_type().is_symlink() => match fs::read_link(path) {
            Ok(target) => format!("still a link to {}", target.display()),
            Err(error) => format!("still a link ({error})"),
        },
        Ok(metadata) if metadata.is_file() => format!(
            "a regular file holding {:?}",
            fs::read_to_string(path).unwrap_or_default()
        ),
        Ok(metadata) => format!("a {:?}", metadata.file_type()),
    }
}

/// `status`, `search` and `sync` of `project`.
fn status_search_sync(project: &Path) -> [Vec<&str>; 3] {
    let project = path_arg(project);
    [
        vec!["status", project],
        vec!["search", "alpha", "-p", project],
        vec!["sync", project],
    ]
}

/// `daemon.pid` is a regular file again, or is gone and no process is left
/// under `project`.
fn daemon_pid_settled(pid_path: &Path, project: &Path) -> bool {
    match fs::symlink_metadata(pid_path) {
        Ok(metadata) => metadata.is_file(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            processes_under(project).is_empty()
        }
        Err(_) => false,
    }
}

/// After a clean index, `daemon.pid` is replaced by `special`, as a pull of a
/// tracked one can do. `status`, `search` and `sync` finish within bounds; a
/// session in the default daemon mode answers and exits at the end of its
/// input; afterwards `daemon.pid` is a regular file again, or is gone with no
/// daemon left; a dangling link's target is never created; and on Linux no
/// process under the project uses more than [`CPU_LIMIT`] of CPU time.
#[track_caller]
fn assert_a_daemon_pid_replacement_settles(special: Special) {
    let scratch = Scratch::new();
    let project = indexed_project(&scratch, "subject");
    let pid_path = place(&project, ".codegraph/daemon.pid", special);
    let what = format!("daemon.pid {special}");
    for args in status_search_sync(&project) {
        let run_what = format!("{} with {what}", args[0]);
        let command = command(scratch.path(), &args);
        run(command, Input::Silent, scratch.path(), &run_what).assert_success();
    }

    let mut cpu = CpuWatch::new(&project);
    let session_what = format!("a daemon-mode session with {what}");
    let mut session = Session::spawn(scratch.path(), &project, Mode::Daemon, &session_what);
    let reply = session.initialize(ANSWER_WITHIN);
    session.answered(reply, "initialize");
    cpu.sample();
    let reply = session.search("alpha", None, ANSWER_WITHIN);
    let found = tool_text(&session.answered(reply, "codegraph_search"), &session_what);
    assert!(
        lists(&found, "alpha"),
        "{session_what}: alpha not found: {found}"
    );
    session.assert_peak_rss_bounded();
    cpu.sample();
    assert!(
        session.close(ANSWER_WITHIN),
        "{session_what}: still running {ANSWER_WITHIN:?} after the end of its input\nstderr:\n{}",
        session.stderr()
    );

    let settled = poll_until(SETTLE_WITHIN, || {
        cpu.sample();
        daemon_pid_settled(&pid_path, &project)
    });
    assert!(
        settled,
        "{what}: {SETTLE_WITHIN:?} after the session ended, daemon.pid is {}; meanwhile {}",
        describe_entry(&pid_path),
        cpu.describe()
    );
    if matches!(special, Special::Dangling) {
        let target = pid_path.with_file_name(DANGLING_TARGET);
        assert!(
            fs::symlink_metadata(&target).is_err(),
            "{what}: the link's target {} was created",
            target.display()
        );
    }
    cpu.assert_below(CPU_LIMIT, &what);
}

#[test]
fn a_daemon_pid_linked_to_stdin_settles() {
    assert_a_daemon_pid_replacement_settles(Special::Link("/dev/stdin"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_daemon_pid_linked_to_dev_zero_settles() {
    assert_a_daemon_pid_replacement_settles(Special::Link("/dev/zero"));
}

#[test]
fn a_dangling_daemon_pid_link_settles() {
    assert_a_daemon_pid_replacement_settles(Special::Dangling);
}

/// After a clean index, the project `config.toml` is replaced by a link to
/// `target`. `status`, `search` and `sync` exit 1 within [`ERROR_WITHIN`]
/// with an error saying it is not a regular file, and a session in either
/// mode never leaves a request unanswered and exits at the end of its input.
#[track_caller]
fn assert_a_project_config_link_is_reported(target: &'static str) {
    let scratch = Scratch::new();
    let project = indexed_project(&scratch, "subject");
    let config = place(&project, ".codegraph/config.toml", Special::Link(target));
    let what = format!(".codegraph/config.toml linked to {target}");
    for args in status_search_sync(&project) {
        let run_what = format!("{} with {what}", args[0]);
        let command = command(scratch.path(), &args);
        let run = run(command, Input::Silent, scratch.path(), &run_what);
        run.assert_not_regular_error(&config);
        assert!(
            run.elapsed <= ERROR_WITHIN,
            "{run_what}: took {:?}, limit {ERROR_WITHIN:?}\n{run}",
            run.elapsed
        );
    }
    for mode in [Mode::Direct, Mode::Daemon] {
        let session_what = format!("a {mode:?} session with {what}");
        Session::spawn(scratch.path(), &project, mode, &session_what).assert_never_hangs();
    }
}

#[test]
fn a_project_config_linked_to_stdin_is_reported() {
    assert_a_project_config_link_is_reported("/dev/stdin");
}

#[cfg(target_os = "linux")]
#[test]
fn a_project_config_linked_to_dev_zero_is_reported() {
    assert_a_project_config_link_is_reported("/dev/zero");
}

/// `status`, `search` and `sync` of `project`, whose `writer.pid` is `what`,
/// all succeed.
#[track_caller]
fn assert_commands_succeed_with(scratch: &Scratch, project: &Path, what: &str) {
    for args in status_search_sync(project) {
        let run_what = format!("{} with {what}", args[0]);
        let command = command(scratch.path(), &args);
        run(command, Input::Silent, scratch.path(), &run_what).assert_success();
    }
}

/// Guard: after a clean index, `writer.pid` is replaced by a link to
/// `target`. `status`, `search` and `sync` still succeed, and a direct
/// session, which needs the writer lock, replaces the link itself with a
/// regular file: it never hangs, reads within bounds, and exits at the end
/// of its input.
#[track_caller]
fn assert_a_writer_pid_link_is_repaired(target: &'static str) {
    let scratch = Scratch::new();
    let project = indexed_project(&scratch, "subject");
    let writer = place(&project, ".codegraph/writer.pid", Special::Link(target));
    let what = format!(".codegraph/writer.pid linked to {target}");
    assert_commands_succeed_with(&scratch, &project, &what);
    let session_what = format!("a direct session with {what}");
    Session::spawn(scratch.path(), &project, Mode::Direct, &session_what).assert_never_hangs();
    let entry = fs::symlink_metadata(&writer).expect("writer.pid after the session");
    assert!(
        entry.file_type().is_file(),
        "{session_what}: writer.pid is still not a regular file: {:?}",
        entry.file_type()
    );
}

#[test]
fn a_writer_pid_linked_to_stdin_is_repaired() {
    assert_a_writer_pid_link_is_repaired("/dev/stdin");
}

#[cfg(target_os = "linux")]
#[test]
fn a_writer_pid_linked_to_dev_zero_is_repaired() {
    assert_a_writer_pid_link_is_repaired("/dev/zero");
}

/// Guard: after a clean index, `writer.pid` is replaced by a directory, which
/// a rename cannot replace. `status`, `search` and `sync` still succeed, and a
/// direct session, which needs the writer lock, exits on its own within
/// [`ANSWER_WITHIN`] with an error naming `writer.pid`; the directory stays.
#[test]
fn a_writer_pid_directory_fails_closed() {
    let scratch = Scratch::new();
    let project = indexed_project(&scratch, "subject");
    let writer = project.join(".codegraph/writer.pid");
    let _ = fs::remove_file(&writer);
    fs::create_dir(&writer).unwrap();
    let what = ".codegraph/writer.pid as a directory";
    assert_commands_succeed_with(&scratch, &project, what);
    let session_what = format!("a direct session with {what}");
    let mut session = Session::spawn(scratch.path(), &project, Mode::Direct, &session_what);
    assert!(
        session.exited_within(ANSWER_WITHIN),
        "{session_what}: still running after {ANSWER_WITHIN:?}\nstderr:\n{}",
        session.stderr()
    );
    assert!(
        session.stderr().contains("writer.pid"),
        "{session_what}: the error must name writer.pid\nstderr:\n{}",
        session.stderr()
    );
    assert!(
        fs::symlink_metadata(&writer).unwrap().is_dir(),
        "{session_what}: the directory at writer.pid was replaced"
    );
}

/// A new project `name` in the scratch directory defining only the function
/// `symbol`, indexed.
fn project_defining(scratch: &Scratch, name: &str, symbol: &str) -> PathBuf {
    let project = scratch.project(name);
    let source = format!("export function {symbol}(): number {{ return 1; }}\n");
    write(&project, &format!("{symbol}.ts"), &source);
    let init = command(scratch.path(), &["init", path_arg(&project)]);
    run(
        init,
        Input::Null,
        scratch.path(),
        &format!("init of {name}"),
    )
    .assert_success();
    project
}

/// `project`'s daemon record, its bytes and the hello of the daemon it names,
/// when `daemon.pid` is a regular file naming a live daemon that answers on
/// the socket the record names.
fn live_record(project: &Path) -> Option<(codegraph_daemon::DaemonLockInfo, Vec<u8>, Value)> {
    let pid_path = codegraph_daemon::daemon_pid_path(project).ok()?;
    if !fs::symlink_metadata(&pid_path).ok()?.is_file() {
        return None;
    }
    let bytes = fs::read(&pid_path).ok()?;
    let info = codegraph_daemon::decode_lock_info(std::str::from_utf8(&bytes).ok()?)?;
    if info.pid == 0 || !codegraph_daemon::is_process_alive(info.pid) {
        return None;
    }
    let client = codegraph_daemon::attach_to_daemon(&info.socket_path).ok()?;
    let answered_by_owner = client.hello["pid"].as_u64() == Some(u64::from(info.pid));
    answered_by_owner.then_some((info, bytes, client.hello))
}

/// A session on `project` in the default daemon mode, the record of the
/// daemon it started once that daemon answers, and the record's bytes.
fn session_with_live_daemon(
    scratch: &Scratch,
    project: &Path,
    what: &str,
) -> (Session, codegraph_daemon::DaemonLockInfo, Vec<u8>) {
    let mut session = Session::spawn(scratch.path(), project, Mode::Daemon, what);
    let reply = session.initialize(ANSWER_WITHIN);
    session.answered(reply, "initialize");
    let mut record = None;
    let up = poll_until(DAEMON_WITHIN, || {
        record = live_record(project);
        record.is_some()
    });
    let pid_path = codegraph_daemon::daemon_pid_path(project).unwrap();
    assert!(
        up,
        "{what}: no live daemon answered within {DAEMON_WITHIN:?}; daemon.pid is {}\nstderr:\n{}",
        describe_entry(&pid_path),
        session.stderr()
    );
    let (info, bytes, _) = record.expect("the record seen live");
    (session, info, bytes)
}

/// Replace `y`'s `daemon.pid` by a relative link to the record of `z`, a
/// sibling project.
fn link_daemon_pid_to_sibling(y: &Path, z: &Path) -> PathBuf {
    let pid_path = codegraph_daemon::daemon_pid_path(y).unwrap();
    let sibling = z.file_name().expect("a named sibling").to_str().unwrap();
    let _ = fs::remove_file(&pid_path);
    let target = format!("../../{sibling}/.codegraph/daemon.pid");
    std::os::unix::fs::symlink(target, &pid_path).unwrap();
    pid_path
}

/// A `daemon.pid` that links to another project's record of a live daemon is
/// no record of this project's daemon. Y defines only `alpha` and Z only
/// `zeta`; Y's `daemon.pid` links to Z's while Z's daemon runs. A session on
/// Y is served from Y's index, never by Z's daemon; Y then gets a daemon of
/// its own, on its own socket, recorded in a regular file; Z's record and
/// daemon are untouched.
#[test]
fn daemon_pid_linked_to_another_projects_live_record() {
    let scratch = Scratch::new();
    let z = project_defining(&scratch, "z", "zeta");
    let y = project_defining(&scratch, "y", "alpha");
    let (_z_session, z_daemon, z_record) = session_with_live_daemon(&scratch, &z, "a session on Z");
    let y_pid_path = link_daemon_pid_to_sibling(&y, &z);

    let what = "a session on Y, whose daemon.pid links to Z's record";
    let mut session = Session::spawn(scratch.path(), &y, Mode::Daemon, what);
    let reply = session.initialize(ANSWER_WITHIN);
    session.answered(reply, "initialize");
    let reply = session.search("zeta", None, ANSWER_WITHIN);
    let text = tool_text(&session.answered(reply, "codegraph_search"), what);
    assert!(
        !lists(&text, "zeta"),
        "{what}: found zeta, which only Z defines: Z's daemon served the session\n{text}"
    );
    let reply = session.search("alpha", None, ANSWER_WITHIN);
    let text = tool_text(&session.answered(reply, "codegraph_search"), what);
    assert!(
        lists(&text, "alpha"),
        "{what}: alpha, which Y defines, not found\n{text}"
    );

    let y_socket = codegraph_daemon::daemon_socket_path(&y).unwrap();
    let mut seen = None;
    let own = poll_until(DAEMON_WITHIN, || {
        seen = live_record(&y).filter(|(info, _, hello)| {
            info.pid != z_daemon.pid && hello["socketPath"].as_str() == y_socket.to_str()
        });
        seen.is_some()
    });
    assert!(
        own,
        "{what}: no daemon of Y's own answered on {} within {DAEMON_WITHIN:?}; Y's daemon.pid is {}",
        y_socket.display(),
        describe_entry(&y_pid_path)
    );
    let z_pid_path = codegraph_daemon::daemon_pid_path(&z).unwrap();
    assert_eq!(
        fs::read(&z_pid_path).unwrap(),
        z_record,
        "Z's record changed"
    );
    assert!(
        codegraph_daemon::is_process_alive(z_daemon.pid),
        "Z's daemon {} exited",
        z_daemon.pid
    );
}

/// Guard: while Y's `daemon.pid` links to Z's record of a live daemon, a
/// session started in a third project X without `--path` (a `--path` session
/// answers only for its own project) that names Y as `projectPath` is answered
/// from Y's index within [`ANSWER_WITHIN`], and not with an error.
#[test]
fn a_project_path_call_is_answered_while_daemon_pid_links_elsewhere() {
    let scratch = Scratch::new();
    let z = project_defining(&scratch, "z", "zeta");
    let y = project_defining(&scratch, "y", "alpha");
    let x = project_defining(&scratch, "x", "xenon");
    let (_z_session, _, _) = session_with_live_daemon(&scratch, &z, "a session on Z");
    link_daemon_pid_to_sibling(&y, &z);

    let what = "a session on X calling with projectPath=Y, whose daemon.pid links to Z's record";
    let mut session = Session::spawn_unpinned(scratch.path(), &x, Mode::Daemon, what);
    let reply = session.initialize(ANSWER_WITHIN);
    session.answered(reply, "initialize");
    let reply = session.search("alpha", Some(&y), ANSWER_WITHIN);
    let text = tool_text(&session.answered(reply, "codegraph_search"), what);
    assert!(
        lists(&text, "alpha"),
        "{what}: alpha, which Y defines, not found\n{text}"
    );
}

/// `codegraph unlock` removes a `daemon.pid` that is a dangling link.
#[test]
fn unlock_removes_a_dangling_daemon_pid_link() {
    let scratch = Scratch::new();
    let project = indexed_project(&scratch, "subject");
    let pid_path = place(&project, ".codegraph/daemon.pid", Special::Dangling);
    let what = "unlock with daemon.pid as a dangling link";
    let unlock = command(scratch.path(), &["unlock", path_arg(&project)]);
    let unlock = run(unlock, Input::Null, scratch.path(), what);
    unlock.assert_success();
    assert!(
        unlock.stdout.contains("Removed lock file"),
        "{what}: no lock file reported as removed\n{unlock}"
    );
    assert!(
        matches!(
            fs::symlink_metadata(&pid_path),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        ),
        "{what}: daemon.pid is {}",
        describe_entry(&pid_path)
    );
}
