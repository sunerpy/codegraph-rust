//! What the C-family pre-parse passes ported from upstream share: a step
//! counter their linear-time tests read.

// The steps the pre-parse passes of this family take on this thread, in a
// test build only (`step`).
#[cfg(test)]
thread_local! {
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `n` steps of a pre-parse pass, in a test build only; other builds
/// compile nothing. A pass counts each byte or line it reads and each byte
/// it writes, so a test that bounds a text's steps by its length fails on a
/// reading that grows faster than the text, however loaded the machine is.
#[inline(always)]
pub(crate) fn step(n: usize) {
    #[cfg(test)]
    STEPS.with(|steps| steps.set(steps.get().saturating_add(n)));
    #[cfg(not(test))]
    let _ = n;
}

/// The steps counted on this thread since the last call, which resets them.
#[cfg(test)]
pub(crate) fn take_steps() -> usize {
    STEPS.with(|steps| steps.replace(0))
}
