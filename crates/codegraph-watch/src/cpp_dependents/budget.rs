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
        Summary {
            work: WORK.get(),
            input: INPUT.get(),
            limit: limit_of(INPUT.get()),
            peak: PEAK.get(),
            spent: self.spent(),
            spent_in: LANES.get().1,
        }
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
