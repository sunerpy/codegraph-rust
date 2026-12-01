//! Links under `.codegraph/` that the index writes through, end to end.
//!
//! A cloned or pulled repository decides what the names under `.codegraph/`
//! are. The full index's two spill files, the daemon's `daemon.log` and the
//! `--debug` diagnostics directory are written by name; each scenario plants
//! one of them (or all of them at once) as a link to a file outside the
//! project, a dangling link, or a link to `/dev/zero`, or a spill as a FIFO,
//! and then runs `init --debug`, `status`, `sync`, `search`, a daemon-mode MCP
//! session and `uninit --force` in child processes, each with a deadline.
//!
//! Every command finishes and succeeds, no file outside the project changes,
//! no new entry appears there, and the target of a dangling link is never
//! created. A `.codegraph` that is itself a link out of the project is refused
//! before any debug log is written.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Upper bound for one command; a run past it is killed and fails its test.
const COMMAND_LIMIT: Duration = Duration::from_secs(20);
/// Address-space cap of every child, so an unbounded read of `/dev/zero`
/// fails there instead of exhausting the host.
const ADDRESS_SPACE_CAP: libc::rlim_t = 2 << 30;
/// Peak resident set a command may reach; a tiny project stays far below it.
const PEAK_RSS_LIMIT_KIB: u64 = 200 * 1024;
/// Upper bound for an MCP answer, and for a session to exit at end of input.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
/// Upper bound for the daemon a session started to exit after its idle
/// timeout.
const QUIET_WITHIN: Duration = Duration::from_secs(30);
/// The daemon's idle timeout in these sessions.
const DAEMON_IDLE_MS: &str = "1000";

/// A fresh scratch directory under the system temp dir. Its path is short, so
/// a project's in-root socket path stays under the `AF_UNIX` limit. Dropping
/// it kills whatever the test left running under it, then removes it.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "cg-il-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    let path = path.canonicalize().expect("canonical scratch path");
                    fs::create_dir(path.join("home")).expect("create scratch home");
                    fs::create_dir(path.join("outside")).expect("create outside dir");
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

    /// The directory outside the project that holds the sentinels and the
    /// targets of dangling links.
    fn outside(&self) -> PathBuf {
        self.0.join("outside")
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
/// cap bounds reads rather than per-thread arena reservations.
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
    /// Finished within [`COMMAND_LIMIT`] and [`PEAK_RSS_LIMIT_KIB`], exit 0.
    #[track_caller]
    fn assert_success(&self) {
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
        assert_eq!(self.code, Some(0), "{} failed\n{self}", self.what);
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

/// Run `command` to completion with a null stdin, killing it at
/// [`COMMAND_LIMIT`]. Output goes to files in `scratch`, so a full pipe never
/// stalls the child.
fn run(mut command: Command, scratch: &Path, what: &str) -> Run {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let stdout_path = scratch.join(format!("run-{serial}.stdout"));
    let stderr_path = scratch.join(format!("run-{serial}.stderr"));
    command
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout_path).expect("create stdout file"))
        .stderr(fs::File::create(&stderr_path).expect("create stderr file"));
    let started = Instant::now();
    let child = command
        .spawn()
        .unwrap_or_else(|error| panic!("{what}: spawn: {error}"));
    let (code, killed, peak_rss_kib) = wait_measured(child, what);
    Run {
        what: what.to_string(),
        code,
        killed,
        peak_rss_kib,
        elapsed: started.elapsed(),
        stdout: fs::read_to_string(&stdout_path).unwrap_or_default(),
        stderr: fs::read_to_string(&stderr_path).unwrap_or_default(),
    }
}

/// Reap `child` with `wait4`, killing it at [`COMMAND_LIMIT`]. On Linux the
/// peak RSS is the child's own `VmHWM`, polled while it runs (`wait4`'s
/// `ru_maxrss` also counts the test process it was forked from); other hosts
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
        let raw = u64::try_from(usage.ru_maxrss).unwrap_or(0);
        if cfg!(target_os = "macos") {
            raw / 1024
        } else {
            raw
        }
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

/// The pids of the processes, other than this one, with a command-line
/// argument that is `dir` or a path under it, whole components only. Linux
/// only (`/proc`); empty elsewhere.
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

/// Kill every process [`processes_under`] finds for `dir`.
fn kill_processes_under(dir: &Path) {
    for pid in processes_under(dir) {
        if let Ok(pid) = libc::pid_t::try_from(pid) {
            // SAFETY: kill(2) with a pid read from /proc; the worst case is a
            // signal to a process that exited meanwhile, which fails harmlessly.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// Poll `condition` every 100 ms until it holds or `within` passes.
fn poll_until(within: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A daemon-mode `serve --mcp` session driven over line-delimited JSON-RPC,
/// every wait bounded: a thread forwards its stdout lines, and its stderr
/// goes to a file.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr_log: PathBuf,
    next_id: i64,
    what: String,
}

impl Session {
    fn spawn(scratch: &Path, project: &Path, what: &str) -> Self {
        let mut command = codegraph(scratch);
        command
            .args(["serve", "--mcp", "--path", path_arg(project)])
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", DAEMON_IDLE_MS)
            .env("CODEGRAPH_DAEMON_RETRY_MS", "200")
            .env("CODEGRAPH_DAEMON_RETRY_MAX_MS", "1000")
            .env("CODEGRAPH_WATCH_DEBOUNCE_MS", "100");
        let stderr_log = scratch.join("session.stderr");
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

    /// The answer to a request, or a failure naming what happened instead.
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
                    let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if value.get("id").and_then(Value::as_i64) == Some(id) {
                        return value;
                    }
                }
                Err(RecvTimeoutError::Timeout) => panic!(
                    "{}: no answer to {method} within {ANSWER_WITHIN:?}\nstderr:\n{}",
                    self.what,
                    self.stderr()
                ),
                Err(RecvTimeoutError::Disconnected) => panic!(
                    "{}: the session closed before answering {method}\nstderr:\n{}",
                    self.what,
                    self.stderr()
                ),
            }
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    /// The session answers `initialize` and a search for `alpha` without an
    /// error, then exits at the end of its input.
    #[track_caller]
    fn assert_answers_a_search(&mut self) {
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "index-root-links", "version": "0" }
        });
        self.request("initialize", params);
        self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        let params = json!({ "name": "codegraph_search", "arguments": { "query": "alpha" } });
        let response = self.request("tools/call", params);
        assert_ne!(
            response["result"]["isError"],
            json!(true),
            "{}: the search failed: {response}\nstderr:\n{}",
            self.what,
            self.stderr()
        );
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("alpha")),
            "{}: the search did not find alpha: {response}",
            self.what
        );
        drop(self.stdin.take());
        let exited = poll_until(ANSWER_WITHIN, || {
            self.child.try_wait().expect("poll the session").is_some()
        });
        assert!(
            exited,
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

/// A name under `.codegraph/` that the index or the daemon writes by name.
#[derive(Clone, Copy, Debug)]
enum Name {
    EdgesSpill,
    RefsSpill,
    DaemonLog,
    /// The `--debug` log directory.
    Diagnostics,
}

impl Name {
    const ALL: [Self; 4] = [
        Self::EdgesSpill,
        Self::RefsSpill,
        Self::DaemonLog,
        Self::Diagnostics,
    ];

    fn file_name(self) -> &'static str {
        match self {
            Self::EdgesSpill => ".index-edges.spill",
            Self::RefsSpill => ".index-refs.spill",
            Self::DaemonLog => "daemon.log",
            Self::Diagnostics => "diagnostics",
        }
    }
}

/// What a test plants at a [`Name`].
#[derive(Clone, Copy, Debug)]
enum Planted {
    /// A link to an existing file outside the project (for
    /// [`Name::Diagnostics`], an existing directory holding a marker file).
    Sentinel,
    /// A link to a path outside the project that does not exist.
    Dangling,
    /// A link to `/dev/zero`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    DevZero,
    /// A FIFO in place of the file.
    Fifo,
}

/// Put `planted` at `.codegraph/<name>` of `project`, with its sentinel or
/// dangling target under `outside`.
fn plant(project: &Path, outside: &Path, name: Name, planted: Planted) {
    let index_root = project.join(".codegraph");
    fs::create_dir_all(&index_root).unwrap();
    let path = index_root.join(name.file_name());
    let sentinel = outside.join(format!("{}.sentinel", name.file_name()));
    let target = match planted {
        Planted::Sentinel => {
            if matches!(name, Name::Diagnostics) {
                fs::create_dir(&sentinel).unwrap();
                fs::write(sentinel.join("marker"), "SENTINEL marker\n").unwrap();
            } else {
                fs::write(&sentinel, format!("SENTINEL {}\n", name.file_name())).unwrap();
            }
            sentinel
        }
        Planted::Dangling => dangling_target(outside, name),
        Planted::DevZero => PathBuf::from("/dev/zero"),
        Planted::Fifo => {
            let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: mkfifo(3) with a NUL-terminated path that outlives the call.
            let made = unsafe { libc::mkfifo(c_path.as_ptr(), 0o644) };
            assert_eq!(
                made,
                0,
                "mkfifo {}: {}",
                path.display(),
                io::Error::last_os_error()
            );
            return;
        }
    };
    std::os::unix::fs::symlink(&target, &path).unwrap();
}

/// Where the dangling link planted at `name` points.
fn dangling_target(outside: &Path, name: Name) -> PathBuf {
    outside.join(format!("{}.missing", name.file_name()))
}

/// Every entry under `dir`, by relative path: a file's bytes, a link's
/// target, `None` for a directory.
fn snapshot(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().display().to_string();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                out.insert(format!("{relative}/"), None);
                walk(root, &path, out);
            } else if meta.file_type().is_symlink() {
                let target = fs::read_link(&path).unwrap();
                out.insert(
                    relative,
                    Some(target.as_os_str().as_encoded_bytes().to_vec()),
                );
            } else {
                out.insert(relative, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// The entries of `after` that are new or differ from `before`, and the
/// entries of `before` that are gone, for a failure message.
fn changes(
    before: &BTreeMap<String, Option<Vec<u8>>>,
    after: &BTreeMap<String, Option<Vec<u8>>>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for (path, content) in after {
        match before.get(path) {
            None => changed.push(format!("new {path}")),
            Some(old) if old != content => changed.push(format!(
                "changed {path}: {:?}",
                content
                    .as_deref()
                    .map(
                        |bytes| String::from_utf8_lossy(&bytes[..bytes.len().min(80)]).into_owned()
                    )
            )),
            Some(_) => {}
        }
    }
    for path in before.keys().filter(|path| !after.contains_key(*path)) {
        changed.push(format!("removed {path}"));
    }
    changed
}

/// A TypeScript project defining `alpha` and `beta`.
fn typescript_project(scratch: &Scratch) -> PathBuf {
    let project = scratch.path().join("p");
    fs::create_dir(&project).unwrap();
    fs::write(
        project.join("a.ts"),
        "export function alpha() { return beta(); }\nexport function beta() { return 1; }\n",
    )
    .unwrap();
    project
}

/// Run the commands a user runs on a cloned project (`init --debug`,
/// `status`, `sync` after an edit, `search`, a daemon-mode MCP session, and
/// `uninit --force`), each finishing and succeeding, and wait for the daemon
/// the session started to exit.
#[track_caller]
fn exercise(scratch: &Scratch, project: &Path, what: &str) {
    let path = path_arg(project);
    let scratch_path = scratch.path();
    run(
        command(scratch_path, &["init", path, "--debug"]),
        scratch_path,
        &format!("init --debug with {what}"),
    )
    .assert_success();
    run(
        command(scratch_path, &["status", path]),
        scratch_path,
        &format!("status with {what}"),
    )
    .assert_success();
    fs::write(
        project.join("c.ts"),
        "export function gamma() { return alpha(); }\n",
    )
    .unwrap();
    run(
        command(scratch_path, &["sync", path]),
        scratch_path,
        &format!("sync with {what}"),
    )
    .assert_success();
    let search = run(
        command(scratch_path, &["search", "alpha", "-p", path]),
        scratch_path,
        &format!("search with {what}"),
    );
    search.assert_success();
    assert!(
        search.stdout.contains("alpha"),
        "search with {what} found no alpha\n{search}"
    );
    let mut session = Session::spawn(scratch_path, project, &format!("a session with {what}"));
    session.assert_answers_a_search();
    drop(session);
    assert!(
        poll_until(QUIET_WITHIN, || processes_under(project).is_empty()),
        "with {what}: processes still running under the project {QUIET_WITHIN:?} after the session: {:?}",
        processes_under(project)
    );
    run(
        command(scratch_path, &["uninit", path, "--force"]),
        scratch_path,
        &format!("uninit --force with {what}"),
    )
    .assert_success();
}

/// Plant `plants` in a fresh project, [`exercise`] it, and check that nothing
/// outside the project changed and that no dangling target was created.
#[track_caller]
fn assert_never_followed(plants: &[(Name, Planted)], extra_links: &[&str]) {
    let scratch = Scratch::new();
    let project = typescript_project(&scratch);
    let outside = scratch.outside();
    for &(name, planted) in plants {
        plant(&project, &outside, name, planted);
    }
    for extra in extra_links {
        let sentinel = outside.join(format!("{extra}.sentinel"));
        fs::write(&sentinel, format!("SENTINEL {extra}\n")).unwrap();
        std::os::unix::fs::symlink(&sentinel, project.join(".codegraph").join(extra)).unwrap();
    }
    let what = plants
        .iter()
        .map(|(name, planted)| format!(".codegraph/{} {planted:?}", name.file_name()))
        .chain(
            extra_links
                .iter()
                .map(|extra| format!(".codegraph/{extra} Sentinel")),
        )
        .collect::<Vec<_>>()
        .join(", ");
    let before = snapshot(&outside);

    exercise(&scratch, &project, &what);

    let after = snapshot(&outside);
    assert!(
        before == after,
        "with {what}: entries outside the project changed: {:#?}",
        changes(&before, &after)
    );
    for &(name, planted) in plants {
        if matches!(planted, Planted::Dangling) {
            let target = dangling_target(&outside, name);
            assert!(
                fs::symlink_metadata(&target).is_err(),
                "with {what}: the dangling target {} was created",
                target.display()
            );
        }
    }
}

/* ------------------------------------------------------------ one name -- */

#[test]
fn edges_spill_linked_to_a_file_outside_is_never_written() {
    assert_never_followed(&[(Name::EdgesSpill, Planted::Sentinel)], &[]);
}

#[test]
fn edges_spill_as_a_dangling_link_creates_nothing_outside() {
    assert_never_followed(&[(Name::EdgesSpill, Planted::Dangling)], &[]);
}

#[cfg(target_os = "linux")]
#[test]
fn edges_spill_linked_to_dev_zero_is_never_written() {
    assert_never_followed(&[(Name::EdgesSpill, Planted::DevZero)], &[]);
}

#[test]
fn refs_spill_linked_to_a_file_outside_is_never_written() {
    assert_never_followed(&[(Name::RefsSpill, Planted::Sentinel)], &[]);
}

#[test]
fn refs_spill_as_a_dangling_link_creates_nothing_outside() {
    assert_never_followed(&[(Name::RefsSpill, Planted::Dangling)], &[]);
}

#[cfg(target_os = "linux")]
#[test]
fn refs_spill_linked_to_dev_zero_is_never_written() {
    assert_never_followed(&[(Name::RefsSpill, Planted::DevZero)], &[]);
}

#[test]
fn daemon_log_linked_to_a_file_outside_is_never_written() {
    assert_never_followed(&[(Name::DaemonLog, Planted::Sentinel)], &[]);
}

#[test]
fn daemon_log_as_a_dangling_link_creates_nothing_outside() {
    assert_never_followed(&[(Name::DaemonLog, Planted::Dangling)], &[]);
}

#[cfg(target_os = "linux")]
#[test]
fn daemon_log_linked_to_dev_zero_is_never_written() {
    assert_never_followed(&[(Name::DaemonLog, Planted::DevZero)], &[]);
}

#[test]
fn diagnostics_linked_to_a_file_outside_is_never_written() {
    assert_never_followed(&[(Name::Diagnostics, Planted::Sentinel)], &[]);
}

#[test]
fn diagnostics_as_a_dangling_link_creates_nothing_outside() {
    assert_never_followed(&[(Name::Diagnostics, Planted::Dangling)], &[]);
}

#[cfg(target_os = "linux")]
#[test]
fn diagnostics_linked_to_dev_zero_is_never_written() {
    assert_never_followed(&[(Name::Diagnostics, Planted::DevZero)], &[]);
}

#[test]
fn edges_spill_as_a_fifo_never_blocks_the_index() {
    assert_never_followed(&[(Name::EdgesSpill, Planted::Fifo)], &[]);
}

#[test]
fn refs_spill_as_a_fifo_never_blocks_the_index() {
    assert_never_followed(&[(Name::RefsSpill, Planted::Fifo)], &[]);
}
/* ---------------------------------------------------------- all at once -- */

/// Every written name linked out of the project at once, beside links at
/// `.gitignore` and `writer.pid`, which the index never writes through today.
#[test]
fn every_written_name_linked_out_of_the_project_at_once() {
    let plants = Name::ALL.map(|name| (name, Planted::Sentinel));
    assert_never_followed(&plants, &[".gitignore", "writer.pid"]);
}

/* -------------------------------------------------- a linked index root -- */

/// A `.codegraph` that is itself a link to an existing directory outside the
/// project is refused by `init --debug` and `sync --debug`, and no
/// `diagnostics/` (or any other entry) appears in that directory.
#[test]
fn a_linked_index_directory_is_refused_before_any_debug_log() {
    let scratch = Scratch::new();
    let project = typescript_project(&scratch);
    let outside = scratch.outside();
    let elsewhere = outside.join("index");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("marker"), "SENTINEL marker\n").unwrap();
    std::os::unix::fs::symlink(&elsewhere, project.join(".codegraph")).unwrap();
    let before = snapshot(&outside);
    let path = path_arg(&project);
    for args in [["init", path, "--debug"], ["sync", path, "--debug"]] {
        let what = format!(
            "{} with .codegraph linked out of the project",
            args.join(" ")
        );
        let refused = run(command(scratch.path(), &args), scratch.path(), &what);
        assert!(
            !refused.killed,
            "{what}: still running after {COMMAND_LIMIT:?}\n{refused}"
        );
        assert_ne!(refused.code, Some(0), "{what} must be refused\n{refused}");
        let after = snapshot(&outside);
        assert!(
            before == after,
            "{what}: entries outside the project changed: {:#?}",
            changes(&before, &after)
        );
    }
}
