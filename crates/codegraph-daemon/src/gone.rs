//! The grace period of state a running writer depends on that went missing.
//!
//! A network share that drops out for a moment, or a checkout tool that swaps
//! a directory, leaves state missing for a short while and then brings it
//! back. A writer keeps running while that lasts and gives up only once the
//! state has stayed missing for [`GONE_GRACE`] (upstream `96abf099`'s grace).

use std::time::{Duration, Instant};

/// How long state a running writer depends on may stay missing before the
/// writer gives up.
pub const GONE_GRACE: Duration = Duration::from_secs(30);

/// The longest grace a test hook may set.
#[cfg(any(test, feature = "test-hooks"))]
const MAX_TEST_GRACE: Duration = Duration::from_secs(600);

/// The test hook naming the grace in milliseconds, read only by a
/// `test-hooks` build.
#[cfg(feature = "test-hooks")]
const TEST_GONE_GRACE_ENV: &str = "CODEGRAPH_TEST_GONE_GRACE_MS";

/// The grace period in force: [`GONE_GRACE`], or in a `test-hooks` build a
/// positive `CODEGRAPH_TEST_GONE_GRACE_MS`.
#[must_use]
pub fn gone_grace() -> Duration {
    #[cfg(feature = "test-hooks")]
    if let Some(grace) = test_grace(std::env::var(TEST_GONE_GRACE_ENV).ok().as_deref()) {
        return grace;
    }
    GONE_GRACE
}

/// The grace a test hook value names: a positive number of milliseconds, cut
/// to [`MAX_TEST_GRACE`]. Anything else leaves the default.
#[cfg(any(test, feature = "test-hooks"))]
fn test_grace(value: Option<&str>) -> Option<Duration> {
    let millis = value?
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|millis| *millis > 0)?;
    Some(Duration::from_millis(millis).min(MAX_TEST_GRACE))
}

/// Since when one piece of state has been missing, as far as a writer saw.
#[derive(Debug, Default)]
pub(crate) struct GoneSince(Option<Instant>);

impl GoneSince {
    /// Note whether the state is `gone` at `now`. True once it has been
    /// missing at every look since it was first seen missing, for at least
    /// `grace`; a look that finds it back starts the count again.
    pub(crate) fn observe(&mut self, gone: bool, now: Instant, grace: Duration) -> bool {
        if !gone {
            self.0 = None;
            return false;
        }
        let since = *self.0.get_or_insert(now);
        now.saturating_duration_since(since) >= grace
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_gone_for_the_whole_grace_is_given_up() {
        let start = Instant::now();
        let grace = Duration::from_secs(30);
        let mut gone = GoneSince::default();
        assert!(!gone.observe(true, start, grace), "first seen missing");
        assert!(!gone.observe(true, start + Duration::from_secs(29), grace));
        assert!(
            gone.observe(true, start + grace, grace),
            "missing for the grace"
        );
    }

    #[test]
    fn state_back_within_the_grace_starts_the_count_again() {
        let start = Instant::now();
        let grace = Duration::from_secs(30);
        let mut gone = GoneSince::default();
        assert!(!gone.observe(true, start, grace));
        assert!(!gone.observe(false, start + Duration::from_secs(20), grace));
        assert!(!gone.observe(true, start + Duration::from_secs(40), grace));
        assert!(
            !gone.observe(true, start + Duration::from_secs(60), grace),
            "missing again for 20 s only"
        );
        assert!(gone.observe(true, start + Duration::from_secs(70), grace));
    }

    #[test]
    fn a_zero_grace_gives_up_at_the_first_look() {
        let mut gone = GoneSince::default();
        assert!(gone.observe(true, Instant::now(), Duration::ZERO));
    }

    #[test]
    fn a_test_hook_sets_a_positive_grace_within_the_cap() {
        assert_eq!(test_grace(Some("1000")), Some(Duration::from_secs(1)));
        assert_eq!(test_grace(Some(" 250 ")), Some(Duration::from_millis(250)));
        assert_eq!(test_grace(Some("999999999")), Some(MAX_TEST_GRACE));
        for unset in [None, Some(""), Some("0"), Some("-5"), Some("soon")] {
            assert_eq!(test_grace(unset), None, "{unset:?}");
        }
    }

    #[test]
    fn the_default_grace_is_thirty_seconds() {
        assert_eq!(GONE_GRACE, Duration::from_secs(30));
    }
}
