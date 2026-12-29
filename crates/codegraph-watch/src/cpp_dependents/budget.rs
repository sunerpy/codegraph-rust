//! The work budget of one sync's C/C++ lanes: what the lanes may do in
//! proportion to what they read, past which the sync stops telling the
//! references a change reaches apart and re-resolves whole every C/C++ file
//! it may reach ([`super::CppChanges::dependent_files`]).
//!
//! The lanes count their work as their tests count it (`step!`: an item of
//! a loop over files, nodes, lines, names, targets or readings, the bytes of
//! a text read or copied) and the bytes the closures, readings and answers
//! they build and keep hold (`kept!`). What they read is the bytes
//! of each file they read, once a file, and each node, edge and reference
//! they read from the index ([`read`], [`read_file`]). The work may reach
//! [`WORK_PER_INPUT`] times what they have read, plus [`WORK_FLOOR`]; the
//! charge that passes that unwinds out of whatever the lane was doing
//! ([`std::panic::resume_unwind`], which runs no panic hook, as salsa
//! cancels a query), dropping what it built, and [`within`] gives [`Spent`].
//! Every charge is checked, so the work never passes the limit by more than
//! one charge, and neither do the bytes the lanes keep.
//!
//! Besides, whatever the lanes count, the process's own memory is read
//! ([`memory::current`]) every [`PROBE_EVERY`] units of work while a lane
//! runs, and once it has grown since the scope's first lane began by
//! [`MEMORY_PER_INPUT`] bytes for each unit read plus [`MEMORY_FLOOR`] (the
//! watermark), the lane unwinds as it does past the work limit. The process
//! is shared with other threads, so whether a lane reaches the watermark
//! may differ from run to run; the files the sync then re-resolves whole
//! give the answers the lanes would, so the graph does not.
//!
//! A sync opens a [`Scope`] around its lanes; outside one, or in a build
//! that aborts on a panic, nothing is limited.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

/// The work the lanes may do for each byte, node or reference they read.
/// Over the edits the lanes' performance is measured by on leveldb, redis,
/// rocksdb and the C/C++ goldens, the most work they had done for each unit
/// read, at any moment of a sync, was 19.28 (rocksdb, six classes coming in
/// a new namespace); more than three times that.
pub(crate) const WORK_PER_INPUT: u64 = 64;

/// The work the lanes may do besides, whatever they read: a small tree's
/// lanes may do several times what they read before they read much (at
/// most 6,000 units on the goldens).
pub(crate) const WORK_FLOOR: u64 = 1 << 20;

/// The bytes the process may grow by while the lanes run, for each byte,
/// node or reference they read. Over the edits the lanes' performance is
/// measured by on leveldb, redis, rocksdb and the C/C++ goldens, on the
/// release builds (Linux's musl with mimalloc, macOS, Windows) and a glibc
/// build, the most the process had grown by in a sync was 5.25 bytes for
/// each unit read then (musl; rocksdb, twelve classes coming in a new
/// namespace: 188 MB for 37.5 million), 2.17 to 2.38 bytes on the other
/// builds; six times that.
pub(crate) const MEMORY_PER_INPUT: u64 = 32;

/// The bytes the process may grow by while the lanes run, besides: on those
/// edits the most it had grown by at a reading was 188 MB (the same edit on
/// musl, at most 85 MB on the other builds), and with [`MEMORY_PER_INPUT`]
/// the watermark was at least 5.4 times the growth at every reading (musl,
/// 30 MB grown with 1.1 million units read), 14.9 times on the other builds.
pub(crate) const MEMORY_FLOOR: u64 = 128 << 20;

/// The work between two readings of the process's memory while a lane
/// runs. A reading is a system call (about a microsecond on Linux), so at
/// most one for 8,192 units of work; what a lane holds without counting it
/// passes the watermark by what it builds between two readings at most.
/// The declared-type lane without its count of what it keeps built up to
/// 18,453 bytes for each unit of work between two readings on the musl
/// release build: 151 MB in 8,192 units, where 16,384 let it pass by 302 MB
/// and put the sync's peak past 500 MiB.
pub(crate) const PROBE_EVERY: u64 = 1 << 13;

/// The payload a lane unwinds with once its work passes the limit.
#[derive(Debug)]
pub(crate) struct Spent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// No sync's lanes run.
    Idle,
    /// A sync's lanes run, outside [`within`].
    Open,
    /// Inside [`within`]: a charge past the limit unwinds.
    Armed,
    /// The work passed the limit, or the memory the watermark.
    Spent,
}

/// What the lanes' memory is measured from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    /// Not read yet in this scope.
    Unread,
    /// The process's memory can't be read here.
    Unknown,
    /// The process's memory when the scope's first lane began.
    At(u64),
}

/// How the watermark is set ([`watermark_mode`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// [`MEMORY_PER_INPUT`] for each unit read and [`MEMORY_FLOOR`], read
    /// every [`PROBE_EVERY`] units of work.
    Real,
    /// This many bytes whatever was read, read at every charge: a test's.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    Fixed(u64),
    /// Not read: the default of this crate's own tests, which share one
    /// process ([`set_mode`]).
    Off,
}

thread_local! {
    static STATE: Cell<State> = const { Cell::new(State::Idle) };
    static WORK: Cell<u64> = const { Cell::new(0) };
    static INPUT: Cell<u64> = const { Cell::new(0) };
    /// The work past which a charge unwinds: [`u64::MAX`] unless armed.
    static LIMIT: Cell<u64> = const { Cell::new(u64::MAX) };
    /// The work past which a charge is looked at again: the lower of
    /// [`LIMIT`] and [`NEXT_PROBE`], so a charge between compares once.
    static TRIP: Cell<u64> = const { Cell::new(u64::MAX) };
    /// The work at which the memory is next read: [`u64::MAX`] unless armed
    /// and readable.
    static NEXT_PROBE: Cell<u64> = const { Cell::new(u64::MAX) };
    /// The most work for each unit read, in thousandths, at the moments
    /// before something more was read and at the end (the diagnostic).
    static PEAK: Cell<u64> = const { Cell::new(0) };
    /// The files whose bytes were read.
    static FILES: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// The lanes [`within`] ran, and the one whose work passed the limit.
    static LANES: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
    /// Whether the lanes stopped at the watermark rather than the limit.
    static BY_MEMORY: Cell<bool> = const { Cell::new(false) };
    static BASE: Cell<Base> = const { Cell::new(Base::Unread) };
    /// The memory readings: how many, the most the process had grown by,
    /// and the most it had grown by for each unit read, in thousandths.
    static GROWN: Cell<(u32, u64, u64)> = const { Cell::new((0, 0, 0)) };
    /// The watermark's mode on this thread, when set ([`set_mode`]).
    #[cfg(any(test, feature = "test-hooks"))]
    static MODE: Cell<Option<Mode>> = const { Cell::new(None) };
    /// What the last scope on this thread did, once it was summed up.
    #[cfg(any(test, feature = "test-hooks"))]
    static LAST: Cell<Option<Summary>> = const { Cell::new(None) };
}

fn limit_of(input: u64) -> u64 {
    input
        .saturating_mul(WORK_PER_INPUT)
        .saturating_add(WORK_FLOOR)
}

/// The watermark for `input` units read, in bytes of growth.
fn watermark_of(input: u64, mode: Mode) -> u64 {
    match mode {
        Mode::Real => input
            .saturating_mul(MEMORY_PER_INPUT)
            .saturating_add(MEMORY_FLOOR),
        Mode::Fixed(bytes) => bytes,
        Mode::Off => u64::MAX,
    }
}

/// The watermark's mode: [`Mode::Real`] in a shipped build. A test build
/// may set it for its thread ([`set_mode`]), and a `test-hooks` build reads
/// `CODEGRAPH_TEST_CPP_LANE_WATERMARK` (bytes, [`Mode::Fixed`]); this
/// crate's own tests leave it off unless they set it.
fn watermark_mode() -> Mode {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(mode) = MODE.get() {
        return mode;
    }
    #[cfg(feature = "test-hooks")]
    {
        static FIXED: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let fixed = FIXED.get_or_init(|| {
            std::env::var("CODEGRAPH_TEST_CPP_LANE_WATERMARK")
                .ok()
                .and_then(|value| value.trim().parse().ok())
        });
        if let Some(bytes) = *fixed {
            return Mode::Fixed(bytes);
        }
    }
    if cfg!(test) { Mode::Off } else { Mode::Real }
}

/// The work between two readings of the memory in `mode`.
fn probe_every(mode: Mode) -> u64 {
    match mode {
        Mode::Real => PROBE_EVERY,
        Mode::Fixed(_) => 1,
        Mode::Off => u64::MAX,
    }
}

fn note_peak() {
    let input = INPUT.get().max(1);
    let ratio = WORK.get().saturating_mul(1000) / input;
    if ratio > PEAK.get() {
        PEAK.set(ratio);
    }
}

/// Sets [`TRIP`] from the limit and the next reading.
fn set_trip() {
    TRIP.set(LIMIT.get().min(NEXT_PROBE.get()));
}

/// Counts `n` units of work, unwinding with [`Spent`] when they pass the
/// limit, or the process's memory the watermark, inside [`within`].
#[inline]
pub(crate) fn charge(n: usize) {
    let work = WORK
        .get()
        .saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
    WORK.set(work);
    if work > TRIP.get() {
        tripped(work);
    }
}

/// A charge past [`TRIP`]: past the limit, or a reading of the memory due.
#[cold]
#[inline(never)]
fn tripped(work: u64) {
    if work > LIMIT.get() {
        spend(false);
    }
    let mode = watermark_mode();
    let Base::At(base) = BASE.get() else {
        NEXT_PROBE.set(u64::MAX);
        set_trip();
        return;
    };
    let Some(now) = memory::current() else {
        BASE.set(Base::Unknown);
        NEXT_PROBE.set(u64::MAX);
        set_trip();
        return;
    };
    let grown = now.saturating_sub(base);
    let input = INPUT.get();
    let (probes, most, per_unit) = GROWN.get();
    GROWN.set((
        probes.saturating_add(1),
        most.max(grown),
        per_unit.max(grown.saturating_mul(1000) / input.max(1)),
    ));
    if grown >= watermark_of(input, mode) {
        spend(true);
    }
    NEXT_PROBE.set(work.saturating_add(probe_every(mode)));
    set_trip();
}

#[cold]
#[inline(never)]
fn spend(by_memory: bool) -> ! {
    STATE.set(State::Spent);
    BY_MEMORY.set(by_memory);
    let (lanes, _) = LANES.get();
    LANES.set((lanes, lanes));
    LIMIT.set(u64::MAX);
    NEXT_PROBE.set(u64::MAX);
    TRIP.set(u64::MAX);
    std::panic::resume_unwind(Box::new(Spent))
}

/// Runs `f` with this thread's work counted apart from what it counted
/// before, and no limit nor reading of the memory: a lane's task on the
/// pool, whose work its caller charges on the lanes' own thread ([`charge`])
/// where the task's work falls in the order it would run there. With the
/// work `f` counted.
pub(crate) fn apart<T>(f: impl FnOnce() -> T) -> (T, u64) {
    /// What the thread counted before, set back however `f` ends.
    struct Restore {
        work: u64,
        trip: u64,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            WORK.set(self.work);
            TRIP.set(self.trip);
        }
    }
    let restore = Restore {
        work: WORK.replace(0),
        trip: TRIP.replace(u64::MAX),
    };
    let out = f();
    let work = WORK.get();
    drop(restore);
    (out, work)
}

/// Counts `n` nodes, edges or references the lanes read.
pub(crate) fn read(n: usize) {
    if STATE.get() == State::Idle {
        return;
    }
    note_peak();
    let input = INPUT
        .get()
        .saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
    INPUT.set(input);
    if STATE.get() == State::Armed {
        LIMIT.set(limit_of(input));
        set_trip();
    }
}

/// Counts the `bytes` of `path`'s text the lanes read, once a file.
pub(crate) fn read_file(path: &str, bytes: usize) {
    if STATE.get() != State::Idle && FILES.with(|files| files.borrow_mut().insert(path.to_string()))
    {
        read(bytes);
    }
}

/// Runs `lane` with its work limited: [`Spent`] when the work passed the
/// limit, or the memory the watermark, now or in an earlier lane of the
/// scope, which then runs no more. Outside a [`Scope`] the lane runs
/// unlimited, and inside another lane as that one runs.
pub(crate) fn within<T>(lane: impl FnOnce() -> T) -> Result<T, Spent> {
    match STATE.get() {
        State::Spent => return Err(Spent),
        // Inside another lane, which a charge past the limit unwinds out of.
        State::Idle | State::Armed => return Ok(lane()),
        State::Open => {}
    }
    if !cfg!(panic = "unwind") {
        return Ok(lane());
    }
    STATE.set(State::Armed);
    let (lanes, spent_in) = LANES.get();
    LANES.set((lanes + 1, spent_in));
    LIMIT.set(limit_of(INPUT.get()));
    let mode = watermark_mode();
    if mode == Mode::Off {
        NEXT_PROBE.set(u64::MAX);
    } else {
        if BASE.get() == Base::Unread {
            BASE.set(memory::current().map_or(Base::Unknown, Base::At));
        }
        NEXT_PROBE.set(if matches!(BASE.get(), Base::At(_)) {
            WORK.get().saturating_add(probe_every(mode))
        } else {
            u64::MAX
        });
    }
    set_trip();
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(lane));
    LIMIT.set(u64::MAX);
    NEXT_PROBE.set(u64::MAX);
    TRIP.set(u64::MAX);
    match ran {
        Ok(out) => {
            STATE.set(State::Open);
            Ok(out)
        }
        Err(payload) if payload.is::<Spent>() => Err(Spent),
        Err(payload) => {
            STATE.set(State::Open);
            std::panic::resume_unwind(payload)
        }
    }
}

/// What a scope's lanes did ([`Scope::summary`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Summary {
    pub(crate) work: u64,
    pub(crate) input: u64,
    pub(crate) limit: u64,
    /// The most work for each unit read, in thousandths.
    pub(crate) peak: u64,
    pub(crate) spent: bool,
    /// The lane whose work passed the limit, or whose memory the watermark,
    /// from 1 in the order they ran (0: none did).
    pub(crate) spent_in: u32,
    /// Whether the lanes stopped at the watermark.
    pub(crate) by_memory: bool,
    /// The readings of the memory while the lanes ran.
    pub(crate) probes: u32,
    /// The most the process had grown by at a reading, in bytes.
    pub(crate) grown: u64,
    /// The most it had grown by at a reading for each unit read then, in
    /// thousandths of a byte.
    pub(crate) grown_peak: u64,
    /// The watermark for what was read in the end, in bytes (0: the memory
    /// was not read).
    pub(crate) watermark: u64,
}

/// One sync's lanes: the work counted from zero, what they read from what
/// the changes the sync recorded read (`rows`). Dropped, nothing is limited.
#[derive(Debug)]
pub(crate) struct Scope(());

impl Scope {
    pub(crate) fn begin(rows: usize) -> Self {
        STATE.set(State::Open);
        WORK.set(0);
        INPUT.set(u64::try_from(rows).unwrap_or(u64::MAX));
        LIMIT.set(u64::MAX);
        NEXT_PROBE.set(u64::MAX);
        TRIP.set(u64::MAX);
        PEAK.set(0);
        LANES.set((0, 0));
        BY_MEMORY.set(false);
        BASE.set(Base::Unread);
        GROWN.set((0, 0, 0));
        FILES.with(|files| files.borrow_mut().clear());
        Self(())
    }

    /// Whether the work passed the limit, or the memory the watermark.
    pub(crate) fn spent(&self) -> bool {
        STATE.get() == State::Spent
    }

    pub(crate) fn summary(&self) -> Summary {
        note_peak();
        let (probes, grown, grown_peak) = GROWN.get();
        let summary = Summary {
            work: WORK.get(),
            input: INPUT.get(),
            limit: limit_of(INPUT.get()),
            peak: PEAK.get(),
            spent: self.spent(),
            spent_in: LANES.get().1,
            by_memory: BY_MEMORY.get(),
            probes,
            grown,
            grown_peak,
            watermark: if matches!(BASE.get(), Base::At(_)) {
                watermark_of(INPUT.get(), watermark_mode())
            } else {
                0
            },
        };
        #[cfg(any(test, feature = "test-hooks"))]
        LAST.set(Some(summary));
        summary
    }
}

/// Runs `f` outside the limit, its work and what it reads not counted: a
/// test's own reading beside the lanes'.
#[cfg(test)]
pub(crate) fn aside<T>(f: impl FnOnce() -> T) -> T {
    let state = STATE.get();
    let kept = (
        WORK.get(),
        INPUT.get(),
        LIMIT.get(),
        PEAK.get(),
        LANES.get(),
        NEXT_PROBE.get(),
        TRIP.get(),
    );
    let files = FILES.with(|files| files.borrow().clone());
    if state != State::Idle {
        STATE.set(State::Open);
    }
    LIMIT.set(u64::MAX);
    NEXT_PROBE.set(u64::MAX);
    TRIP.set(u64::MAX);
    let out = f();
    STATE.set(state);
    WORK.set(kept.0);
    INPUT.set(kept.1);
    LIMIT.set(kept.2);
    PEAK.set(kept.3);
    LANES.set(kept.4);
    NEXT_PROBE.set(kept.5);
    TRIP.set(kept.6);
    FILES.with(|now| *now.borrow_mut() = files);
    out
}

impl Drop for Scope {
    fn drop(&mut self) {
        STATE.set(State::Idle);
        LIMIT.set(u64::MAX);
        NEXT_PROBE.set(u64::MAX);
        TRIP.set(u64::MAX);
        FILES.with(|files| files.borrow_mut().clear());
    }
}

/// Sets the watermark's mode for the lanes on this thread (`None`: the
/// build's own, [`watermark_mode`]).
#[cfg(any(test, feature = "test-hooks"))]
pub(crate) fn set_mode(mode: Option<Mode>) {
    MODE.set(mode);
}

/// What the last scope on this thread did, once it was summed up.
#[cfg(any(test, feature = "test-hooks"))]
pub(crate) fn last() -> Option<Summary> {
    LAST.get()
}

/// The seams other crates' tests set the lanes' watermark by, on the
/// thread a sync runs on (an in-process driver's), and read what the last
/// scope did; a `codegraph` process of a `test-hooks` build reads
/// `CODEGRAPH_TEST_CPP_LANE_WATERMARK` instead.
#[cfg(feature = "test-hooks")]
pub mod test_hooks {
    /// The watermark at `bytes` of growth whatever the lanes read, the
    /// memory read at every charge (`None`: the build's own).
    pub fn set_memory_watermark(bytes: Option<u64>) {
        super::set_mode(bytes.map(super::Mode::Fixed));
    }

    /// Whether the last scope on this thread whose lanes were summed up
    /// stopped at the watermark (`None`: no scope was).
    #[must_use]
    pub fn last_stopped_at_the_watermark() -> Option<bool> {
        super::last().map(|summary| summary.spent && summary.by_memory)
    }
}

/// The process's own memory.
pub(crate) mod memory {
    /// The bytes of memory the process holds now, as the system counts what
    /// it has to keep for it: on Linux its resident pages less those shared
    /// with files (`/proc/self/statm`), on macOS its physical footprint
    /// (`proc_pid_rusage`), on Windows its private committed bytes
    /// (`GetProcessMemoryInfo`). `None` where they can't be read.
    #[cfg(target_os = "linux")]
    pub(crate) fn current() -> Option<u64> {
        use std::os::unix::fs::FileExt as _;
        thread_local! {
            /// `/proc/self/statm`, opened once a thread and read again from
            /// its start.
            static STATM: std::cell::RefCell<Option<std::fs::File>> =
                const { std::cell::RefCell::new(None) };
        }
        let page = page_size()?;
        let mut buffer = [0u8; 128];
        let read = STATM.with(|statm| {
            let mut statm = statm.borrow_mut();
            if statm.is_none() {
                *statm = std::fs::File::open("/proc/self/statm").ok();
            }
            let read = statm.as_ref()?.read_at(&mut buffer, 0).ok();
            if read.is_none() {
                *statm = None;
            }
            read
        })?;
        // size resident shared text lib data dt, in pages.
        let mut fields = std::str::from_utf8(&buffer[..read])
            .ok()?
            .split_ascii_whitespace()
            .map(|field| field.parse::<u64>().ok());
        let resident = fields.nth(1)??;
        let shared = fields.next()??;
        Some(resident.saturating_sub(shared).saturating_mul(page))
    }

    /// The page size, from the auxiliary vector the kernel handed the
    /// process (`AT_PAGESZ`), read once.
    #[cfg(target_os = "linux")]
    fn page_size() -> Option<u64> {
        static PAGE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        *PAGE.get_or_init(|| {
            const AT_PAGESZ: usize = 6;
            const WORD: usize = std::mem::size_of::<usize>();
            let auxv = std::fs::read("/proc/self/auxv").ok()?;
            // (type, value) pairs of native words.
            let words: Vec<usize> = auxv
                .as_chunks::<WORD>()
                .0
                .iter()
                .map(|word| usize::from_ne_bytes(*word))
                .collect();
            words
                .as_chunks::<2>()
                .0
                .iter()
                .find(|pair| pair[0] == AT_PAGESZ)
                .and_then(|pair| u64::try_from(pair[1]).ok())
                .filter(|&page| page > 0)
        })
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn current() -> Option<u64> {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
        // SAFETY: `info` is a writable buffer the size of the
        // `RUSAGE_INFO_V2` flavor's record, which the call fills in; the
        // process asks about itself.
        let status = unsafe {
            libc::proc_pid_rusage(
                libc::getpid(),
                libc::RUSAGE_INFO_V2,
                info.as_mut_ptr().cast(),
            )
        };
        // SAFETY: a zeroed record is a valid one, and the call filled it in.
        (status == 0).then(|| unsafe { info.assume_init() }.ri_phys_footprint)
    }

    #[cfg(windows)]
    pub(crate) fn current() -> Option<u64> {
        /// `PROCESS_MEMORY_COUNTERS`.
        #[repr(C)]
        #[derive(Default)]
        struct Counters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
        }
        let size = u32::try_from(std::mem::size_of::<Counters>()).ok()?;
        let mut counters = Counters {
            cb: size,
            ..Counters::default()
        };
        // SAFETY: the pseudo handle of the current process needs no closing,
        // and `counters` is a writable PROCESS_MEMORY_COUNTERS of `size`
        // bytes.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, size) };
        (ok != 0).then(|| u64::try_from(counters.pagefile_usage).unwrap_or(u64::MAX))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    pub(crate) fn current() -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether the process's memory is read here: where the binary ships.
    const READ_HERE: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));

    /// Sets the watermark's mode on this thread for as long as it lives.
    struct ModeGuard;

    impl ModeGuard {
        fn set(mode: Mode) -> Self {
            set_mode(Some(mode));
            Self
        }
    }

    impl Drop for ModeGuard {
        fn drop(&mut self) {
            set_mode(None);
        }
    }

    /// The process's memory is read where the binary ships, and it holds
    /// what a thread holds: 256 MiB written grows it by at least three
    /// quarters of that in one of three tries (the other tests of the
    /// process may free some meanwhile).
    #[test]
    fn the_process_memory_is_read_and_holds_what_a_thread_writes() {
        let Some(first) = memory::current() else {
            if READ_HERE {
                panic!("the process's memory is not read");
            }
            return;
        };
        assert!(first > 0, "the process holds no memory");
        let mut grew = Vec::new();
        for _ in 0..3 {
            let before = memory::current().expect("the memory read again");
            let held: Vec<Vec<u8>> = (0..256)
                .map(|at| vec![u8::try_from(at % 251).unwrap() | 1; 1 << 20])
                .collect();
            let after = memory::current().expect("the memory read again");
            let grown = after.saturating_sub(before);
            drop(held);
            if grown >= 192 << 20 {
                return;
            }
            grew.push(grown);
        }
        panic!("256 MiB written grew the process's memory by {grew:?} bytes");
    }

    /// A lane past the watermark stops there as it does past the work
    /// limit: the scope is spent, by memory, in that lane, and runs no more
    /// lanes.
    #[test]
    fn a_lane_past_the_memory_watermark_stops_there() {
        let scope = Scope::begin(0);
        let guard = ModeGuard::set(Mode::Fixed(0));
        let ran = within(|| {
            for _ in 0..16 {
                charge(1);
            }
        });
        drop(guard);
        let summary = scope.summary();
        assert!(ran.is_err(), "the lane ran past the watermark: {summary:?}");
        assert!(
            summary.spent && summary.by_memory && summary.spent_in == 1,
            "{summary:?}"
        );
        assert!(within(|| ()).is_err(), "a later lane ran");
        drop(scope);
        // Outside a scope nothing is limited.
        let _guard = ModeGuard::set(Mode::Fixed(0));
        assert!(within(|| charge(16)).is_ok());
    }

    /// The watermark the lanes ship with: a lane whose memory grows past
    /// [`MEMORY_FLOOR`] (it read nothing) stops, however little work it
    /// counts for what it holds, within two readings of it and the 64 MiB
    /// the other tests of the process may free meanwhile.
    #[test]
    fn a_lane_holding_more_than_the_watermark_stops_whatever_it_counts() {
        if memory::current().is_none() {
            if READ_HERE {
                panic!("the process's memory is not read");
            }
            return;
        }
        let scope = Scope::begin(0);
        let guard = ModeGuard::set(Mode::Real);
        const CHUNK: usize = 1 << 10;
        let most = usize::try_from(2 * MEMORY_FLOOR).unwrap();
        let mut held: Vec<Vec<u8>> = Vec::new();
        let ran = within(|| {
            while held.len() * CHUNK < most {
                held.push(vec![1; CHUNK]);
                charge(1);
            }
        });
        drop(guard);
        let summary = scope.summary();
        let bytes = held.len() * CHUNK;
        drop(held);
        assert!(
            ran.is_err() && summary.by_memory && summary.spent_in == 1,
            "a lane holding {bytes} bytes and counting {} units ran on: {summary:?}",
            summary.work
        );
        assert!(summary.work < WORK_FLOOR, "{summary:?}");
        let slack = 2 * usize::try_from(PROBE_EVERY).unwrap() * CHUNK + (64 << 20);
        assert!(
            bytes <= usize::try_from(MEMORY_FLOOR).unwrap() + slack,
            "the lane stopped holding {bytes} bytes: {summary:?}"
        );
    }

    /// This crate's tests share one process, so a lane reads no memory in
    /// them unless its test sets the watermark.
    #[test]
    fn a_lane_in_these_tests_reads_no_memory_unless_its_test_asks() {
        let scope = Scope::begin(0);
        assert!(within(|| charge(usize::try_from(4 * PROBE_EVERY).unwrap())).is_ok());
        let summary = scope.summary();
        assert_eq!(
            (summary.probes, summary.by_memory),
            (0, false),
            "{summary:?}"
        );
    }

    /// Readings of the memory on the release builds the binary ships as
    /// (Linux musl with mimalloc, macOS arm64, Windows x64) and on a glibc
    /// build: the plan's edits on leveldb, redis, rocksdb and the C/C++
    /// goldens, and rocksdb's six new classes with 6, 12 and 24 names,
    /// synced with every reading recorded (read every 16,384 units, about
    /// 108,600 readings a build). Of each
    /// build's readings these are the ones a watermark of so many bytes for
    /// each unit read plus a floor comes closest to, whatever the two are:
    /// (build, bytes grown since the first lane began, units read then).
    const RELEASE_READINGS: &[(&str, u64, u64)] = &[
        ("x86_64-unknown-linux-musl", 14_274_560, 17_177),
        ("x86_64-unknown-linux-musl", 20_721_664, 67_094),
        ("x86_64-unknown-linux-musl", 31_272_960, 1_087_033),
        ("x86_64-unknown-linux-musl", 50_221_056, 4_790_867),
        ("x86_64-unknown-linux-musl", 196_964_352, 37_494_885),
        // The most an earlier musl build grew by (rocksdb, twelve names
        // removed), with what its sync had read in the end.
        ("x86_64-unknown-linux-musl", 205_914_112, 37_542_632),
        ("aarch64-apple-darwin", 2_228_224, 10_035),
        ("aarch64-apple-darwin", 3_522_560, 16_192),
        ("aarch64-apple-darwin", 4_538_368, 98_879),
        ("aarch64-apple-darwin", 81_428_608, 37_494_430),
        ("x86_64-pc-windows-msvc", 5_832_704, 16_192),
        ("x86_64-pc-windows-msvc", 6_365_184, 98_879),
        ("x86_64-pc-windows-msvc", 89_108_480, 37_495_322),
        ("x86_64-unknown-linux-gnu", 1_511_424, 10_006),
        ("x86_64-unknown-linux-gnu", 3_698_688, 28_180),
        ("x86_64-unknown-linux-gnu", 6_234_112, 1_098_021),
        ("x86_64-unknown-linux-gnu", 82_608_128, 37_495_322),
    ];

    /// The watermark the lanes ship with is at least four times what any
    /// release build's memory had grown by at a reading on those edits, so
    /// a real edit's lanes stop at it on no platform unless something else
    /// in the process holds three times as much again meanwhile.
    #[test]
    fn the_shipped_watermark_is_four_times_what_the_release_builds_grew_by() {
        for &(build, grown, read) in RELEASE_READINGS {
            let watermark = watermark_of(read, Mode::Real);
            assert!(
                watermark >= 4 * grown,
                "{build}: grown by {grown} bytes at {read} units read, more than a quarter of \
                 the watermark, {watermark} bytes ({:.2} times the growth)",
                watermark as f64 / grown as f64
            );
        }
    }

    /// A lane that holds what it does not count passes the watermark by what
    /// it builds between its last two readings. Measured on the musl release
    /// build with the declared-type lane's count of what it keeps taken out
    /// (a slot for every tested name in every text mentioning one, counted by
    /// nothing), a header declaring a class and n / 2 classes besides removed
    /// while n / 2 headers declare the class too, at n = 16,000: read every
    /// 16,384 units, the lane stopped at a reading 442,621,952 bytes grown,
    /// where the reading before had not reached a watermark of 140,293,968
    /// (16 bytes a unit read); read every 8,192, at 291,614,720 bytes grown
    /// past 146,370,208. (Units of work between the two readings, bytes grown
    /// at the second, a watermark the first had not reached.)
    const BETWEEN_READINGS: &[(u64, u64, u64)] = &[
        (16_384, 442_621_952, 140_293_968),
        (8_192, 291_614_720, 146_370_208),
    ];

    /// Those syncs, read every 16,384 units, on each shape and size of the
    /// stress check where only the watermark stopped the lane: (shape, n, the
    /// sync's peak RSS in MiB, bytes grown at the reading the lane stopped
    /// at, units read then, a fresh init's peak RSS in MiB).
    const STOPPED_SYNCS: &[(&str, u64, u64, u64, u64, u64)] = &[
        ("gone", 4_000, 235, 142_385_152, 160_785, 70),
        ("gone", 8_000, 270, 166_866_944, 306_785, 94),
        ("gone", 16_000, 311, 168_349_696, 598_785, 127),
        ("comes and goes", 4_000, 243, 143_507_456, 160_785, 76),
        ("comes and goes", 8_000, 270, 158_326_784, 306_785, 103),
        ("comes and goes", 16_000, 306, 174_059_520, 598_785, 147),
        ("gone, many headers", 2_000, 326, 231_305_216, 71_765, 53),
        ("gone, many headers", 4_000, 494, 404_611_072, 115_765, 58),
        ("gone, many headers", 8_000, 533, 440_373_248, 203_765, 72),
        ("gone, many headers", 16_000, 544, 442_617_856, 379_765, 94),
        ("gone, many names", 2_000, 305, 209_756_160, 365_765, 93),
        ("gone, many names", 4_000, 358, 265_752_576, 367_765, 95),
        ("gone, many names", 8_000, 477, 384_200_704, 371_765, 90),
        ("gone, many names", 16_000, 543, 442_626_048, 379_765, 91),
    ];

    /// A reading every [`PROBE_EVERY`] units keeps those syncs under the
    /// stress check's bar, max(2 × fresh init, 500 MiB): what the process
    /// held besides the growth, plus the watermark for what was read at the
    /// stop, plus what the lane builds in [`PROBE_EVERY`] units of work at
    /// the most it built for each unit between two readings above. A lane
    /// building faster in part of an interval passes by more: the bound is
    /// per reading.
    #[test]
    fn what_a_lane_builds_between_two_readings_keeps_its_sync_under_the_bar() {
        let per_unit = BETWEEN_READINGS
            .iter()
            .map(|&(units, grown, below)| (grown - below).div_ceil(units))
            .max()
            .expect("a reading interval measured");
        let between = per_unit * PROBE_EVERY;
        for &(shape, n, peak_mib, grown, read, fresh_mib) in STOPPED_SYNCS {
            let held = (peak_mib << 20).saturating_sub(grown);
            let watermark = watermark_of(read, Mode::Real);
            let peak = held.saturating_add(watermark).saturating_add(between);
            let bar = (2 * fresh_mib).max(500) << 20;
            assert!(
                peak <= bar,
                "{shape} at {n}: {held} bytes held besides the growth, a watermark of {watermark} \
                 at {read} units read and {between} built in {PROBE_EVERY} units of work \
                 ({per_unit} a unit) come to {peak} bytes, past the bar's {bar}"
            );
        }
    }
}
