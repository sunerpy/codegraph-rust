//! What the operating system says a process is, for judging a record that
//! names it.
//!
//! A pid in `daemon.pid` or in an HTTP registry entry proves nothing once the
//! OS has given that number to another program, and a process that does not
//! answer cannot vouch for itself. What the OS reports about the process is the
//! evidence left. A daemon runs `<exe> serve --mcp --path <root>` and a
//! background HTTP server `<exe> serve --http --http-addr <addr>` (see
//! [`crate::spawn`]), from an executable whose file name starts with
//! `codegraph`.
//!
//! - Linux and Android read `/proc/<pid>`: the `exe` link, `cmdline`, and the
//!   name and start time in `stat` (with the boot time from `/proc/stat`), all
//!   through one handle on the directory, so every read describes the same
//!   process even when its pid is reused meanwhile.
//! - Other Unix systems run `ps -o lstart= -o command= -p <pid>`, which joins
//!   the arguments with spaces.
//! - Windows asks for the image path (`QueryFullProcessImageNameW`) and the
//!   creation time (`GetProcessTimes`); it reads no command line.
//!
//! Each lookup is bounded ([`lookup_budget`]). What the OS will not say is
//! absent, and absence is never evidence: a process nothing could be read about
//! is [`HolderKind::Unknown`], and a caller keeps whatever names it.

use std::sync::mpsc;
use std::thread;
#[cfg(any(test, windows))]
use std::time::UNIX_EPOCH;
use std::time::{Duration, Instant, SystemTime};

/// How long one lookup may take, unless a test build raises it.
pub const LOOKUP_BUDGET: Duration = Duration::from_secs(2);

/// The longest budget a lookup is given, whatever the caller asks for.
const MAX_LOOKUP_BUDGET: Duration = Duration::from_secs(600);

/// The prefix of the file name of every CodeGraph executable.
const PROGRAM_PREFIX: &str = "codegraph";

/// Env var a `test-hooks` build reads for the lookup budget, in milliseconds:
/// on a loaded machine `ps` can take longer than [`LOOKUP_BUDGET`] to start.
#[cfg(feature = "test-hooks")]
const TEST_LOOKUP_BUDGET_ENV: &str = "CODEGRAPH_TEST_PROCESS_LOOKUP_MS";

/// The kind of CodeGraph server a record says runs at its pid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerRole {
    /// A project daemon, started as `<exe> serve --mcp --path <root>`.
    Daemon,
    /// A background HTTP MCP server, started as `<exe> serve --http ...`.
    Http,
}

impl ServerRole {
    /// The flag that, with `serve`, marks a command line of this role.
    fn flag(self) -> &'static str {
        match self {
            Self::Daemon => "--mcp",
            Self::Http => "--http",
        }
    }
}

/// What a live process named by a record is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HolderKind {
    /// A CodeGraph server of the role asked about, as far as the OS shows; and
    /// always this process itself.
    CodeGraphServer,
    /// Provably some other program, or a CodeGraph process in another role.
    Other,
    /// The OS said nothing about it. Never evidence either way.
    Unknown,
}

/// A process's arguments as the OS reports them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandLine {
    /// Each argument as the process received it, the program first.
    Argv(Vec<String>),
    /// All arguments joined with spaces (`ps -o command=`), so a space inside
    /// an argument cannot be told from a separator.
    Joined(String),
}

/// What the OS reports about one process. Every field but `pid` may be
/// absent: the OS withholds some of it from other users, and some of it does
/// not exist for every process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessDescription {
    /// The process described.
    pub pid: u32,
    /// The file name of the process's executable, with no directory.
    pub exe_name: Option<String>,
    /// The process's arguments.
    pub command_line: Option<CommandLine>,
    /// The short name the kernel keeps for the process: Linux `comm`, or the
    /// name `ps` shows in parentheses when it may not read the arguments.
    /// [`classify`] consults it only when neither the executable nor the
    /// arguments are known.
    pub short_name: Option<String>,
    /// When the process started, on the wall clock. Linux derives it from the
    /// boot time, which moves whenever the wall clock is set, so there it can
    /// drift from the time the process really started; [`Self::boot_start`]
    /// does not.
    pub started_at: Option<SystemTime>,
    /// Where the process's start sits on the boot clock (Linux only).
    pub boot_start: Option<BootStart>,
}

/// Where a process's start sits on the boot clock: the boot it started in and
/// the clock ticks after that boot when it started (Linux's `boot_id` and the
/// start time in `/proc/<pid>/stat`). Within one boot no two processes that
/// had the same pid started at the same tick, and setting the wall clock
/// changes neither number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootStart {
    /// The kernel's `boot_id` for the boot the process started in.
    pub boot_id: String,
    /// Clock ticks after that boot when the process started.
    pub ticks: u64,
}

impl ProcessDescription {
    /// The description, when the OS reported anything at all.
    fn known(self) -> Option<Self> {
        let known = self.exe_name.is_some()
            || self.command_line.is_some()
            || self.short_name.is_some()
            || self.started_at.is_some()
            || self.boot_start.is_some();
        known.then_some(self)
    }
}

/// The budget for one lookup: [`LOOKUP_BUDGET`], or in a `test-hooks` build a
/// positive `CODEGRAPH_TEST_PROCESS_LOOKUP_MS`.
pub fn lookup_budget() -> Duration {
    #[cfg(feature = "test-hooks")]
    if let Some(budget) = test_budget(std::env::var(TEST_LOOKUP_BUDGET_ENV).ok().as_deref()) {
        return budget;
    }
    LOOKUP_BUDGET
}

/// The budget a test hook value names: a positive number of milliseconds, cut
/// to [`MAX_LOOKUP_BUDGET`]. Anything else leaves the default.
#[cfg(any(test, feature = "test-hooks"))]
fn test_budget(value: Option<&str>) -> Option<Duration> {
    let millis = value?
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|millis| *millis > 0)?;
    Some(Duration::from_millis(millis).min(MAX_LOOKUP_BUDGET))
}

/// What the OS says process `pid` is, within `budget`. `None` when the process
/// is gone, the OS reports nothing about it, or the budget runs out first.
pub fn describe(pid: u32, budget: Duration) -> Option<ProcessDescription> {
    describe_within(pid, budget, os::describe)
}

/// [`describe`] with the OS query passed in. The query runs on a thread of its
/// own and gets the deadline, so a stalled read (a `/proc` file of a process
/// the kernel is busy with, a `ps` that does not start) cannot hold the caller
/// past `budget`. A query still running then is abandoned; `ps` kills its child
/// at the same deadline.
fn describe_within(
    pid: u32,
    budget: Duration,
    query: fn(u32, Instant) -> Option<ProcessDescription>,
) -> Option<ProcessDescription> {
    if pid == 0 {
        return None;
    }
    let budget = budget.min(MAX_LOOKUP_BUDGET);
    let deadline = Instant::now() + budget;
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("codegraph-process-lookup".to_string())
        .spawn(move || {
            // After a timeout nobody listens any more, which is fine.
            let _ = sender.send(query(pid, deadline));
        })
        .ok()?;
    receiver.recv_timeout(budget).ok().flatten()
}

/// What `description` says about a record that names its process as a server
/// of `role`.
///
/// The executable's file name decides when the OS reports it, the program in
/// the arguments when it does not, and the kernel's short name when neither is
/// known: a name that does not start with `codegraph` (ignoring ASCII case) is
/// [`HolderKind::Other`]. With a CodeGraph name, arguments that lack `serve`
/// or the role's flag (`--mcp`, `--http`) are `Other` too; arguments the OS
/// withholds are no evidence against the role. Nothing known is
/// [`HolderKind::Unknown`]. This process is never `Other`: whatever names it,
/// it is a CodeGraph process.
pub fn classify(description: Option<&ProcessDescription>, role: ServerRole) -> HolderKind {
    let Some(description) = description else {
        return HolderKind::Unknown;
    };
    if description.pid == std::process::id() {
        return HolderKind::CodeGraphServer;
    }
    let names_codegraph = match (&description.exe_name, &description.command_line) {
        (Some(exe), _) => starts_with_codegraph(exe),
        (None, Some(line)) => line.program_starts_with_codegraph(),
        (None, None) => match &description.short_name {
            Some(name) => starts_with_codegraph(name),
            None => return HolderKind::Unknown,
        },
    };
    let serves_role = description
        .command_line
        .as_ref()
        .is_none_or(|line| line.serves(role));
    if names_codegraph && serves_role {
        HolderKind::CodeGraphServer
    } else {
        HolderKind::Other
    }
}

impl CommandLine {
    /// Whether the file name of the program this line runs starts with
    /// `codegraph`. Where the program ends in a joined line is unknown, so any
    /// reading of it that does counts.
    fn program_starts_with_codegraph(&self) -> bool {
        match self {
            Self::Argv(argv) => argv
                .first()
                .is_some_and(|program| starts_with_codegraph(file_name(program))),
            Self::Joined(line) => line
                .match_indices(' ')
                .map(|(end, _)| &line[..end])
                .chain(std::iter::once(line.as_str()))
                .any(|program| starts_with_codegraph(file_name(program))),
        }
    }

    /// Whether the arguments after the program include `serve` and the flag
    /// of `role`.
    fn serves(&self, role: ServerRole) -> bool {
        let arguments: Vec<&str> = match self {
            Self::Argv(argv) => argv.iter().skip(1).map(String::as_str).collect(),
            Self::Joined(line) => line.split_ascii_whitespace().skip(1).collect(),
        };
        arguments.contains(&"serve") && arguments.contains(&role.flag())
    }
}

/// Whether a file name starts with `codegraph`, ignoring ASCII case as the
/// usual Windows and macOS file systems do.
fn starts_with_codegraph(name: &str) -> bool {
    name.get(..PROGRAM_PREFIX.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(PROGRAM_PREFIX))
}

/// The part of a Unix path after its last `/`.
fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod os {
    use std::fs::File;
    use std::io::Read as _;
    use std::os::fd::OwnedFd;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use rustix::fs::{Mode, OFlags};

    use super::{BootStart, CommandLine, ProcessDescription, file_name};
    use super::{parse_boot_time, parse_cmdline, parse_proc_stat};

    /// Read `/proc/<pid>` through one handle on the directory: once the
    /// process is gone, reads through it fail rather than describe whichever
    /// process gets the pid next. Another user's `exe` link is unreadable, its
    /// `cmdline` and `stat` are not; a kernel thread or a zombie has no
    /// `cmdline` and no `exe`.
    pub(super) fn describe(pid: u32, _deadline: Instant) -> Option<ProcessDescription> {
        let dir = rustix::fs::open(
            format!("/proc/{pid}"),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?;
        let stat = read_entry(&dir, "stat")
            .and_then(|stat| parse_proc_stat(&String::from_utf8_lossy(&stat)));
        let argv = read_entry(&dir, "cmdline").and_then(|cmdline| parse_cmdline(&cmdline));
        let exe_name = rustix::fs::readlinkat(&dir, "exe", Vec::new())
            .ok()
            .map(|target| file_name(&target.to_string_lossy()).to_string());
        let (short_name, started_at, boot_start) = match stat {
            Some((name, ticks)) => (
                Some(name),
                start_time(ticks),
                boot_id().map(|boot_id| BootStart { boot_id, ticks }),
            ),
            None => (None, None, None),
        };
        ProcessDescription {
            pid,
            exe_name,
            command_line: argv.map(CommandLine::Argv),
            short_name,
            started_at,
            boot_start,
        }
        .known()
    }

    /// The kernel's id for the running boot, which every process of the boot
    /// shares.
    fn boot_id() -> Option<String> {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let id = id.trim();
        (!id.is_empty()).then(|| id.to_string())
    }

    /// The contents of the file `name` in the process directory `dir`.
    fn read_entry(dir: &OwnedFd, name: &str) -> Option<Vec<u8>> {
        let file =
            rustix::fs::openat(dir, name, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).ok()?;
        let mut bytes = Vec::new();
        File::from(file).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    }

    /// The wall-clock time `ticks` clock ticks after boot.
    fn start_time(ticks: u64) -> Option<SystemTime> {
        let boot = parse_boot_time(&std::fs::read_to_string("/proc/stat").ok()?)?;
        let per_second = rustix::param::clock_ticks_per_second();
        if per_second == 0 {
            return None;
        }
        // The remainder is below `per_second`, so its nanoseconds fit a u64.
        let fraction = u128::from(ticks % per_second) * 1_000_000_000 / u128::from(per_second);
        let since_boot = Duration::from_secs(ticks / per_second)
            + Duration::from_nanos(u64::try_from(fraction).ok()?);
        UNIX_EPOCH
            .checked_add(Duration::from_secs(boot))?
            .checked_add(since_boot)
    }
}

/// The command name and the start time (clock ticks after boot, field 22) in
/// a `/proc/<pid>/stat` line. The name sits in parentheses and may itself hold
/// spaces and parentheses, so the fields are counted from the last `)`.
#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn parse_proc_stat(stat: &str) -> Option<(String, u64)> {
    let (head, tail) = stat.rsplit_once(')')?;
    let (_, name) = head.split_once('(')?;
    // `tail` starts at field 3 (the state), so field 22 is its twentieth.
    let ticks = tail.split_ascii_whitespace().nth(19)?.parse().ok()?;
    Some((name.to_string(), ticks))
}

/// The boot time, in seconds since the epoch, from the `btime` line of
/// `/proc/stat`.
#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn parse_boot_time(stat: &str) -> Option<u64> {
    stat.lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
}

/// The arguments in a `/proc/<pid>/cmdline`, each ended by a NUL. A kernel
/// thread or a zombie has none.
#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn parse_cmdline(bytes: &[u8]) -> Option<Vec<String>> {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if bytes.is_empty() {
        return None;
    }
    Some(
        bytes
            .split(|byte| *byte == 0)
            .map(|argument| String::from_utf8_lossy(argument).into_owned())
            .collect(),
    )
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
mod os {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    use super::{ProcessDescription, parse_ps_output};

    /// Ask `ps` (macOS and the BSDs have no `/proc`).
    pub(super) fn describe(pid: u32, deadline: Instant) -> Option<ProcessDescription> {
        let output = run_ps(i32::try_from(pid).ok()?, deadline)?;
        parse_ps_output(pid, &String::from_utf8_lossy(&output))
    }

    /// What `ps` prints about `pid`, or `None` when it fails, finds no such
    /// process, or is still running at `deadline`, when it is killed. The C
    /// time locale and UTC make the start time it prints parseable.
    fn run_ps(pid: i32, deadline: Instant) -> Option<Vec<u8>> {
        // console-window-guard: Unix only; there is no console window to hide.
        let mut child = Command::new("/bin/ps")
            .args(["-ww", "-o", "lstart=", "-o", "command=", "-p"])
            .arg(pid.to_string())
            .env_remove("LC_ALL")
            .env("LC_TIME", "C")
            .env("TZ", "UTC0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let (sender, receiver) = mpsc::sync_channel(1);
        let reader = child.stdout.take().and_then(|mut stdout| {
            thread::Builder::new()
                .name("codegraph-process-lookup-ps".to_string())
                .spawn(move || {
                    let mut output = Vec::new();
                    let read = stdout.read_to_end(&mut output);
                    let _ = sender.send(read.map(|_| output));
                })
                .ok()
        });
        let output = if reader.is_some() {
            receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok()
        } else {
            None
        };
        if output.is_none() {
            let _ = child.kill();
        }
        let status = child.wait().ok();
        if let Some(reader) = reader {
            let _ = reader.join();
        }
        match (output, status) {
            (Some(Ok(output)), Some(status)) if status.success() => Some(output),
            _ => None,
        }
    }
}

/// A description from `ps -o lstart= -o command=` output: the start time in
/// the C locale and UTC (`Wed Dec  2 10:15:32 2026`), then the arguments
/// joined with spaces, or the short name in parentheses when `ps` may not read
/// them. `None` when the start time does not parse, since only it shows where
/// the arguments begin.
#[cfg(any(test, all(unix, not(any(target_os = "linux", target_os = "android")))))]
fn parse_ps_output(pid: u32, output: &str) -> Option<ProcessDescription> {
    let line = output.lines().find(|line| !line.trim().is_empty())?;
    let mut rest = line.trim_start();
    let mut fields = [""; 5];
    for field in &mut fields {
        let (head, tail) = rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len()));
        *field = head;
        rest = tail.trim_start();
    }
    let started_at = parse_lstart(fields)?;
    let command = rest.trim_end();
    let (command_line, short_name) = match command
        .strip_prefix('(')
        .and_then(|inner| inner.strip_suffix(')'))
    {
        Some(name) => (None, Some(name.to_string())),
        None if command.is_empty() => (None, None),
        None => (Some(CommandLine::Joined(command.to_string())), None),
    };
    ProcessDescription {
        pid,
        exe_name: None,
        command_line,
        short_name,
        started_at: Some(started_at),
        boot_start: None,
    }
    .known()
}

/// A `ps` start time in the C locale (`Wed Dec  2 10:15:32 2026`), read as
/// UTC.
#[cfg(any(test, all(unix, not(any(target_os = "linux", target_os = "android")))))]
fn parse_lstart([_weekday, month, day, clock, year]: [&str; 5]) -> Option<SystemTime> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS.iter().position(|name| *name == month)?;
    let month = time::Month::try_from(u8::try_from(month + 1).ok()?).ok()?;
    let mut clock = clock.split(':').map(str::parse::<u8>);
    let (Some(Ok(hour)), Some(Ok(minute)), Some(Ok(second)), None) =
        (clock.next(), clock.next(), clock.next(), clock.next())
    else {
        return None;
    };
    let date = time::Date::from_calendar_date(year.parse().ok()?, month, day.parse().ok()?).ok()?;
    let clock = time::Time::from_hms(hour, minute, second).ok()?;
    Some(
        time::PrimitiveDateTime::new(date, clock)
            .assume_utc()
            .into(),
    )
}

#[cfg(windows)]
mod os {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt as _;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use std::path::Path;
    use std::time::{Instant, SystemTime};

    use windows_sys::Win32::Foundation::{FALSE, FILETIME, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    use super::{ProcessDescription, filetime_to_system_time};

    /// Open the process for limited query access, which another user's
    /// process usually refuses, and read its image path and creation time.
    /// A process that has exited is described as gone, though its pid opens
    /// for as long as anyone (the console host, an antivirus) still holds a
    /// handle to it.
    pub(super) fn describe(pid: u32, _deadline: Instant) -> Option<ProcessDescription> {
        // SAFETY: an FFI call; null is failure, anything else a handle owned below.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: `OpenProcess` succeeded, so `raw` is a handle nobody else owns.
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        if has_exited(&process) {
            return None;
        }
        ProcessDescription {
            pid,
            exe_name: image_name(&process),
            command_line: None,
            short_name: None,
            started_at: creation_time(&process),
            boot_start: None,
        }
        .known()
    }

    /// Whether `process` has exited, as `is_process_alive` judges it: an exit
    /// code other than `STILL_ACTIVE`. A code that cannot be read proves
    /// nothing.
    fn has_exited(process: &OwnedHandle) -> bool {
        let mut code = 0u32;
        // SAFETY: one writable u32 out-parameter that outlives the call.
        let read = unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) };
        read != FALSE && code != STILL_ACTIVE as u32
    }

    /// The file name of the image `process` runs.
    fn image_name(process: &OwnedHandle) -> Option<String> {
        let mut buffer = vec![0u16; 32_768];
        let mut length = u32::try_from(buffer.len()).ok()?;
        // SAFETY: `buffer` holds `length` writable UTF-16 units; the call writes
        // at most that many and stores how many it wrote in `length`.
        let named = unsafe {
            QueryFullProcessImageNameW(
                process.as_raw_handle(),
                PROCESS_NAME_WIN32,
                buffer.as_mut_ptr(),
                &mut length,
            )
        };
        if named == FALSE {
            return None;
        }
        buffer.truncate(usize::try_from(length).ok()?);
        let path = OsString::from_wide(&buffer);
        Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    }

    /// When `process` was created.
    fn creation_time(process: &OwnedHandle) -> Option<SystemTime> {
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        // SAFETY: four writable FILETIME out-parameters that outlive the call.
        let timed = unsafe {
            GetProcessTimes(
                process.as_raw_handle(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };
        if timed == FALSE {
            return None;
        }
        filetime_to_system_time(
            (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        )
    }
}

/// A Windows `FILETIME`, 100 ns intervals since 1601-01-01 UTC, as a
/// [`SystemTime`].
#[cfg(any(test, windows))]
fn filetime_to_system_time(intervals: u64) -> Option<SystemTime> {
    /// 1970-01-01 in `FILETIME` intervals.
    const UNIX_EPOCH_INTERVALS: u64 = 116_444_736_000_000_000;
    const INTERVALS_PER_SECOND: u64 = 10_000_000;
    let since_epoch = intervals.checked_sub(UNIX_EPOCH_INTERVALS)?;
    UNIX_EPOCH.checked_add(
        Duration::from_secs(since_epoch / INTERVALS_PER_SECOND)
            + Duration::from_nanos(since_epoch % INTERVALS_PER_SECOND * 100),
    )
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command, Stdio};

    use super::*;
    use crate::process::is_process_alive;
    use HolderKind::{CodeGraphServer, Other, Unknown};

    /// A budget the lookups of these tests cannot run out of on a busy machine.
    const BUDGET: Duration = Duration::from_secs(60);

    /// A pid that is not this process's; classification never checks liveness.
    fn other_pid() -> u32 {
        std::process::id().wrapping_add(1).max(1)
    }

    fn describing(
        exe_name: Option<&str>,
        command_line: Option<CommandLine>,
        short_name: Option<&str>,
    ) -> ProcessDescription {
        ProcessDescription {
            pid: other_pid(),
            exe_name: exe_name.map(str::to_string),
            command_line,
            short_name: short_name.map(str::to_string),
            started_at: None,
            boot_start: None,
        }
    }

    fn argv(arguments: &[&str]) -> Option<CommandLine> {
        Some(CommandLine::Argv(
            arguments
                .iter()
                .map(|argument| (*argument).to_string())
                .collect(),
        ))
    }

    fn joined(line: &str) -> Option<CommandLine> {
        Some(CommandLine::Joined(line.to_string()))
    }

    /// Both roles' answers for one description.
    fn kinds(description: &ProcessDescription) -> (HolderKind, HolderKind) {
        (
            classify(Some(description), ServerRole::Daemon),
            classify(Some(description), ServerRole::Http),
        )
    }

    #[test]
    fn the_arguments_tell_a_daemon_from_an_http_server() {
        let daemon = argv(&["/usr/local/bin/codegraph", "serve", "--mcp", "--path", "/p"]);
        assert_eq!(
            kinds(&describing(Some("codegraph"), daemon, None)),
            (CodeGraphServer, Other)
        );
        let http = argv(&["codegraph", "serve", "--http", "--http-addr", "127.0.0.1:0"]);
        assert_eq!(
            kinds(&describing(Some("codegraph"), http, None)),
            (Other, CodeGraphServer)
        );
        let status = argv(&["codegraph", "status"]);
        assert_eq!(
            kinds(&describing(Some("codegraph"), status, None)),
            (Other, Other)
        );
        // A flag that only looks like the role's is not it.
        let lookalike = argv(&["codegraph", "serve", "--mcp-ish"]);
        assert_eq!(
            kinds(&describing(Some("codegraph"), lookalike, None)),
            (Other, Other)
        );
    }

    #[test]
    fn the_executable_decides_over_the_arguments() {
        // A script that calls itself codegraph still runs under python.
        let spoofed = argv(&["codegraph", "serve", "--mcp", "--http"]);
        assert_eq!(
            kinds(&describing(Some("python3"), spoofed, None)),
            (Other, Other)
        );
        // Linux names a replaced executable `<name> (deleted)`.
        let daemon = argv(&["/opt/cg/codegraph", "serve", "--mcp", "--path", "/p"]);
        assert_eq!(
            kinds(&describing(Some("codegraph (deleted)"), daemon, None)),
            (CodeGraphServer, Other)
        );
        // Windows reports only the image: its name decides alone.
        let windows = describing(Some("CodeGraph.EXE"), None, None);
        assert_eq!(kinds(&windows), (CodeGraphServer, CodeGraphServer));
        assert_eq!(
            kinds(&describing(Some("PING.EXE"), None, None)),
            (Other, Other)
        );
        // The short name never overrides a known executable.
        let named = describing(Some("codegraph"), None, Some("kthreadd"));
        assert_eq!(kinds(&named), (CodeGraphServer, CodeGraphServer));
    }

    #[test]
    fn without_the_executable_the_program_in_the_arguments_decides() {
        // Another user's process on Linux: `exe` is unreadable, `cmdline` is not.
        let init = describing(None, argv(&["/sbin/init"]), Some("systemd"));
        assert_eq!(kinds(&init), (Other, Other));
        let daemon = argv(&[
            "/home/u/.local/bin/codegraph",
            "serve",
            "--mcp",
            "--path",
            "/p",
        ]);
        assert_eq!(
            kinds(&describing(None, daemon, None)),
            (CodeGraphServer, Other)
        );
        let sleeper = describing(None, argv(&["sleep", "serve", "--mcp"]), None);
        assert_eq!(kinds(&sleeper), (Other, Other));
    }

    #[test]
    fn a_joined_command_line_counts_every_reading_of_its_program() {
        let spaced_dir = joined("/Users/me/My Tools/codegraph serve --mcp --path /p");
        assert_eq!(
            kinds(&describing(None, spaced_dir, None)),
            (CodeGraphServer, Other)
        );
        let spaced_name = joined("/Applications/codegraph 2 serve --http --http-addr :0");
        assert_eq!(
            kinds(&describing(None, spaced_name, None)),
            (Other, CodeGraphServer)
        );
        assert_eq!(
            kinds(&describing(None, joined("sleep 60"), None)),
            (Other, Other)
        );
        let disguised = joined("/bin/sleep codegraph serve --mcp");
        assert_eq!(kinds(&describing(None, disguised, None)), (Other, Other));
    }

    #[test]
    fn the_short_name_decides_only_when_nothing_else_is_known() {
        let kernel_thread = describing(None, None, Some("kthreadd"));
        assert_eq!(kinds(&kernel_thread), (Other, Other));
        let zombie = describing(None, None, Some("codegraph"));
        assert_eq!(kinds(&zombie), (CodeGraphServer, CodeGraphServer));
        assert_eq!(kinds(&describing(None, None, None)), (Unknown, Unknown));
        assert_eq!(classify(None, ServerRole::Daemon), Unknown);
        assert_eq!(classify(None, ServerRole::Http), Unknown);
    }

    #[test]
    fn this_process_is_never_another_program() {
        let mut description = describing(Some("sleep"), argv(&["sleep", "1"]), Some("sleep"));
        description.pid = std::process::id();
        assert_eq!(kinds(&description), (CodeGraphServer, CodeGraphServer));
    }

    #[test]
    fn proc_stat_fields_are_counted_from_the_last_parenthesis() {
        let tail = "S 1 1234 1234 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 3 0 987654 1000 200";
        assert_eq!(
            parse_proc_stat(&format!("1234 (codegraph) {tail}\n")),
            Some(("codegraph".to_string(), 987_654))
        );
        assert_eq!(
            parse_proc_stat(&format!("77 ((a) b (c)) {tail}")),
            Some(("(a) b (c)".to_string(), 987_654))
        );
        assert_eq!(parse_proc_stat("1234 (codegraph) S 1 1234"), None);
        assert_eq!(parse_proc_stat(""), None);
    }

    #[test]
    fn the_boot_time_is_the_btime_line() {
        let stat = "cpu  1 2 3 4\nintr 5\nbtime 1795512285\nprocesses 9\n";
        assert_eq!(parse_boot_time(stat), Some(1_795_512_285));
        assert_eq!(parse_boot_time("cpu  1 2 3 4\n"), None);
    }

    #[test]
    fn cmdline_arguments_end_at_each_nul() {
        assert_eq!(
            parse_cmdline(b"/usr/bin/sleep\x0030\x00"),
            Some(vec!["/usr/bin/sleep".to_string(), "30".to_string()])
        );
        assert_eq!(
            parse_cmdline(b"a\x00\x00b\x00"),
            Some(vec!["a".to_string(), String::new(), "b".to_string()])
        );
        assert_eq!(parse_cmdline(b""), None);
        assert_eq!(parse_cmdline(b"\x00"), None);
    }

    #[test]
    fn ps_output_starts_with_the_start_time_in_utc() {
        let started = SystemTime::from(time::macros::datetime!(2026-12-02 10:15:32 UTC));
        let daemon = parse_ps_output(
            42,
            "Wed Dec  2 10:15:32 2026     /usr/local/bin/codegraph serve --mcp --path /p\n",
        )
        .expect("a ps line");
        assert_eq!(daemon.pid, 42);
        assert_eq!(daemon.started_at, Some(started));
        assert_eq!(
            daemon.command_line,
            joined("/usr/local/bin/codegraph serve --mcp --path /p")
        );
        assert_eq!((daemon.exe_name, daemon.short_name), (None, None));
        // `ps` shows only the short name, in parentheses, when it may not read
        // the arguments.
        let hidden = parse_ps_output(1, "Mon Nov 30 08:00:00 2026 (launchd)\n").expect("a ps line");
        assert_eq!(
            (hidden.command_line, hidden.short_name),
            (None, Some("launchd".to_string()))
        );
        assert_eq!(parse_ps_output(1, ""), None);
        assert_eq!(parse_ps_output(1, "-\n"), None);
        assert_eq!(
            parse_ps_output(1, "Wed Foo  2 10:15:32 2026 sleep 1\n"),
            None
        );
        assert_eq!(parse_ps_output(1, "Wed Dec  2 10:15 2026 sleep 1\n"), None);
    }

    #[test]
    fn filetime_counts_from_1601() {
        assert_eq!(
            filetime_to_system_time(116_444_736_000_000_000),
            Some(UNIX_EPOCH)
        );
        assert_eq!(
            filetime_to_system_time(116_444_736_000_000_000 + 10_000_001),
            Some(UNIX_EPOCH + Duration::from_nanos(1_000_000_100))
        );
        assert_eq!(filetime_to_system_time(1), None);
    }

    #[test]
    fn the_test_hook_names_a_positive_budget() {
        assert_eq!(test_budget(None), None);
        assert_eq!(test_budget(Some("")), None);
        assert_eq!(test_budget(Some("soon")), None);
        assert_eq!(test_budget(Some("0")), None);
        assert_eq!(test_budget(Some(" 60000 ")), Some(Duration::from_secs(60)));
        assert_eq!(test_budget(Some("999999999")), Some(MAX_LOOKUP_BUDGET));
    }

    /// A long-lived process that is not CodeGraph, killed and reaped on drop.
    struct Unrelated(Child);

    impl Unrelated {
        fn start() -> Self {
            #[cfg(unix)]
            let mut command = Command::new("sleep");
            #[cfg(unix)]
            command.arg("60");
            #[cfg(windows)]
            let mut command = Command::new("ping");
            #[cfg(windows)]
            command.args(["-n", "60", "127.0.0.1"]);
            let child = command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start an unrelated process");
            let unrelated = Self(child);
            unrelated.wait_for_its_arguments();
            unrelated
        }

        /// Linux returns from `spawn` once the child's exec has replaced its
        /// memory, before the new program's arguments are set up: until then
        /// its `cmdline` reads empty. Wait for them, so a description sees the
        /// program the child became.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        fn wait_for_its_arguments(&self) {
            let cmdline = format!("/proc/{}/cmdline", self.pid());
            let deadline = Instant::now() + BUDGET;
            while std::fs::read(&cmdline).map_or(true, |bytes| bytes.is_empty()) {
                assert!(Instant::now() < deadline, "{cmdline} stayed empty");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        fn wait_for_its_arguments(&self) {}

        fn pid(&self) -> u32 {
            self.0.id()
        }

        /// Kill and reap it, returning its pid, now nobody's.
        fn end(mut self) -> u32 {
            let pid = self.pid();
            let _ = self.0.kill();
            let _ = self.0.wait();
            pid
        }
    }

    impl Drop for Unrelated {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn this_process_is_described_and_is_a_codegraph_server() {
        let description = describe(std::process::id(), BUDGET).expect("this process is described");
        assert_eq!(description.pid, std::process::id());
        let started = description
            .started_at
            .expect("this process has a start time");
        let now = SystemTime::now();
        assert!(
            started <= now + Duration::from_secs(2),
            "{started:?} is after {now:?}"
        );
        assert!(
            started + Duration::from_secs(24 * 3600) >= now,
            "{started:?} is a day before {now:?}"
        );
        #[cfg(unix)]
        assert!(description.command_line.is_some(), "{description:?}");
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        assert!(description.exe_name.is_some(), "{description:?}");
        assert_eq!(kinds(&description), (CodeGraphServer, CodeGraphServer));
    }

    /// Linux places this process's start on the boot clock: the running
    /// boot's id and the start tick in its `stat`, the same at every look.
    /// Other systems place nothing there.
    #[test]
    fn this_process_is_placed_on_the_boot_clock_on_linux_only() {
        let first = describe(std::process::id(), BUDGET).expect("this process is described");
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let start = first.boot_start.clone().expect("a start on the boot clock");
            let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
            assert_eq!(start.boot_id, boot_id.trim());
            let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
            assert_eq!(
                Some(start.ticks),
                parse_proc_stat(&stat).map(|(_, ticks)| ticks)
            );
            let again = describe(std::process::id(), BUDGET).expect("described again");
            assert_eq!(again.boot_start, Some(start));
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        assert_eq!(first.boot_start, None, "{first:?}");
    }

    #[test]
    fn an_unrelated_child_is_another_program() {
        let before = SystemTime::now();
        let unrelated = Unrelated::start();
        let after = SystemTime::now();
        let description = describe(unrelated.pid(), BUDGET).expect("a live child is described");
        assert_eq!(kinds(&description), (Other, Other), "{description:?}");
        // `ps` prints whole seconds and Linux's boot time is whole seconds too.
        let started = description
            .started_at
            .expect("a live child has a start time");
        assert!(
            started + Duration::from_secs(2) >= before,
            "{started:?} before {before:?}"
        );
        assert!(
            started <= after + Duration::from_secs(2),
            "{started:?} after {after:?}"
        );
        #[cfg(any(target_os = "linux", target_os = "android"))]
        assert_eq!(description.command_line, argv(&["sleep", "60"]));
        #[cfg(windows)]
        assert!(
            description
                .exe_name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case("ping.exe")),
            "{description:?}"
        );
        drop(unrelated);
    }

    #[test]
    fn a_dead_pid_is_unknown() {
        // A reaped child's pid is nobody's until the OS hands it out again;
        // try again on the rare reuse in between.
        let dead = (0..5)
            .map(|_| Unrelated::start().end())
            .find(|pid| !is_process_alive(*pid))
            .expect("a dead pid");
        assert_eq!(describe(dead, BUDGET), None);
        assert_eq!(
            classify(describe(dead, BUDGET).as_ref(), ServerRole::Daemon),
            Unknown
        );
        assert_eq!(describe(0, BUDGET), None);
        assert_eq!(describe(4_000_000_000, BUDGET), None);
    }

    #[test]
    fn a_lookup_that_runs_out_says_nothing() {
        fn stalls(pid: u32, _deadline: Instant) -> Option<ProcessDescription> {
            thread::sleep(Duration::from_secs(5));
            Some(ProcessDescription {
                pid,
                ..describing(Some("codegraph"), None, None)
            })
        }
        let started = Instant::now();
        let description = describe_within(std::process::id(), Duration::from_millis(100), stalls);
        assert_eq!(description, None);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(classify(description.as_ref(), ServerRole::Http), Unknown);
    }
}
