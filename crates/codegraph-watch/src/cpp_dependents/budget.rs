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
//! A sync opens a [`Scope`] around its lanes; outside one, or in a build
//! that aborts on a panic, nothing is limited.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

/// The work the lanes may do for each byte, node or reference they read.
/// Over the edits the lanes' performance is measured by on leveldb, redis,
/// rocksdb and the C/C++ goldens, the most work they had done for each unit
/// read, at any moment of a sync, was 18.51 (rocksdb, six classes coming in
/// a new namespace); more than three times that.
pub(crate) const WORK_PER_INPUT: u64 = 64;

/// The work the lanes may do besides, whatever they read: a small tree's
/// lanes may do several times what they read before they read much (at
/// most 6,000 units on the goldens).
pub(crate) const WORK_FLOOR: u64 = 1 << 20;

/// The bytes the process may grow by while the lanes run, for each byte,
/// node or reference they read.
#[allow(dead_code)]
pub(crate) const MEMORY_PER_INPUT: u64 = 64;

/// The bytes the process may grow by while the lanes run, besides.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const MEMORY_FLOOR: u64 = 256 << 20;

/// The work between two readings of the process's memory while a lane
/// runs.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const PROBE_EVERY: u64 = 1 << 16;

/// The payload a lane unwinds with once its work passes the limit.
#[derive(Debug)]
pub(crate) struct Spent;

/// How the lanes' memory watermark is set ([`set_mode`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Mode {
    /// [`MEMORY_PER_INPUT`] for each unit read and [`MEMORY_FLOOR`], read
    /// every [`PROBE_EVERY`] units of work.
    Real,
    /// This many bytes whatever was read, read at every charge: a test's.
    Fixed(u64),
    /// Not read: the default of this crate's own tests, which share one
    /// process.
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// No sync's lanes run.
    Idle,
    /// A sync's lanes run, outside [`within`].
    Open,
    /// Inside [`within`]: a charge past the limit unwinds.
    Armed,
    /// The work passed the limit.
    Spent,
}

thread_local! {
    static STATE: Cell<State> = const { Cell::new(State::Idle) };
    static WORK: Cell<u64> = const { Cell::new(0) };
    static INPUT: Cell<u64> = const { Cell::new(0) };
    /// The work past which a charge unwinds: [`u64::MAX`] unless armed.
    static LIMIT: Cell<u64> = const { Cell::new(u64::MAX) };
    /// The most work for each unit read, in thousandths, at the moments
    /// before something more was read and at the end (the diagnostic).
    static PEAK: Cell<u64> = const { Cell::new(0) };
    /// The files whose bytes were read.
    static FILES: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// The lanes [`within`] ran, and the one whose work passed the limit.
    static LANES: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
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

fn note_peak() {
    let input = INPUT.get().max(1);
    let ratio = WORK.get().saturating_mul(1000) / input;
    if ratio > PEAK.get() {
        PEAK.set(ratio);
    }
}

/// Counts `n` units of work, unwinding with [`Spent`] when they pass the
/// limit inside [`within`].
#[inline]
pub(crate) fn charge(n: usize) {
    let work = WORK
        .get()
        .saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
    WORK.set(work);
    if work > LIMIT.get() {
        spend();
    }
}

#[cold]
#[inline(never)]
fn spend() -> ! {
    STATE.set(State::Spent);
    let (lanes, _) = LANES.get();
    LANES.set((lanes, lanes));
    LIMIT.set(u64::MAX);
    std::panic::resume_unwind(Box::new(Spent))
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
/// limit, now or in an earlier lane of the scope, which then runs no more.
/// Outside a [`Scope`] the lane runs unlimited, and inside another lane as
/// that one runs.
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
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(lane));
    LIMIT.set(u64::MAX);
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
    /// The lane whose work passed the limit, from 1 in the order they ran
    /// (0: none did).
    pub(crate) spent_in: u32,
    /// Whether the lanes stopped at the memory watermark.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub(crate) by_memory: bool,
    /// The readings of the memory while the lanes ran.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) probes: u32,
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
        PEAK.set(0);
        LANES.set((0, 0));
        FILES.with(|files| files.borrow_mut().clear());
        Self(())
    }

    /// Whether the work passed the limit.
    pub(crate) fn spent(&self) -> bool {
        STATE.get() == State::Spent
    }

    pub(crate) fn summary(&self) -> Summary {
        note_peak();
        let summary = Summary {
            work: WORK.get(),
            input: INPUT.get(),
            limit: limit_of(INPUT.get()),
            peak: PEAK.get(),
            spent: self.spent(),
            spent_in: LANES.get().1,
            by_memory: false,
            probes: 0,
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
    );
    let files = FILES.with(|files| files.borrow().clone());
    if state != State::Idle {
        STATE.set(State::Open);
    }
    LIMIT.set(u64::MAX);
    let out = f();
    STATE.set(state);
    WORK.set(kept.0);
    INPUT.set(kept.1);
    LIMIT.set(kept.2);
    PEAK.set(kept.3);
    LANES.set(kept.4);
    FILES.with(|now| *now.borrow_mut() = files);
    out
}

impl Drop for Scope {
    fn drop(&mut self) {
        STATE.set(State::Idle);
        LIMIT.set(u64::MAX);
        FILES.with(|files| files.borrow_mut().clear());
    }
}

/// Sets the watermark's mode for the lanes on this thread (`None`: the
/// build's own).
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
#[cfg(test)]
pub(crate) mod memory {
    /// The bytes of memory the process holds now (`None`: not read).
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
    /// counts for what it holds, within two readings of it.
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
        let slack = 2 * usize::try_from(PROBE_EVERY).unwrap() * CHUNK;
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
}
