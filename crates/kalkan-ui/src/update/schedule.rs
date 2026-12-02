//! When to look for a new release: at most once a day, and at most three
//! failed attempts a day. Pure logic over unix seconds; the caller persists
//! `State` (see `options`).

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds in a day: the minimum gap between two successful checks.
pub const DAY: u64 = 86_400;
/// Failed attempts allowed in one day before giving up until the next.
pub const MAX_FAILURES: u8 = 3;

/// Seconds since the unix epoch (0 if the clock is before it).
pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[derive(Default, Serialize, Deserialize, Debug, PartialEq)]
#[serde(default)]
pub struct State {
    /// When the last successful check happened; 0 means never.
    pub last_check: u64,
    /// Failed attempts counted on day `failures_day`.
    pub failures: u8,
    /// The day (`now / DAY`) the failures were counted on.
    pub failures_day: u64,
}

impl State {
    /// Whether a check should run now.
    pub fn due(&self, now: u64) -> bool {
        if self.failures >= MAX_FAILURES && self.failures_day == now / DAY {
            return false;
        }
        // A clock set back (`now < last_check`) counts as due.
        self.last_check == 0 || now < self.last_check || now - self.last_check >= DAY
    }

    /// Records a successful check and forgets earlier failures.
    pub fn checked(&mut self, now: u64) {
        self.last_check = now;
        self.failures = 0;
        self.failures_day = 0;
    }

    /// Counts a failure on today's tally, which starts over when the day
    /// changed. Returns whether another attempt is still allowed today.
    pub fn failed(&mut self, now: u64) -> bool {
        let day = now / DAY;
        if self.failures_day != day {
            self.failures = 0;
            self.failures_day = day;
        }
        self.failures = self.failures.saturating_add(1);
        self.failures < MAX_FAILURES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Midnight of an arbitrary day, so "same day" arithmetic is exact.
    const T: u64 = 20_000 * DAY;

    #[test]
    fn never_checked_is_due() {
        assert!(State::default().due(T));
        assert!(State::default().due(0));
    }

    #[test]
    fn due_only_after_a_full_day() {
        let mut state = State::default();
        state.checked(T + 100);
        assert!(!state.due(T + 100));
        assert!(!state.due(T + 100 + DAY - 1));
        assert!(state.due(T + 100 + DAY));
    }

    #[test]
    fn a_clock_set_back_is_due() {
        let mut state = State::default();
        state.checked(T + 100);
        assert!(state.due(T + 99));
        assert!(state.due(0));
    }

    #[test]
    fn three_failures_in_a_day_stop_the_retries() {
        let mut state = State::default();
        assert!(state.failed(T + 10));
        assert!(state.due(T + 20));
        assert!(state.failed(T + 30));
        assert!(!state.failed(T + 40));
        assert!(!state.due(T + 50));
        assert!(!state.due(T + DAY - 1));
        assert!(state.due(T + DAY));
        // The first failure of the next day starts a new tally.
        assert!(state.failed(T + DAY + 5));
        assert_eq!((state.failures, state.failures_day), (1, T / DAY + 1));
    }

    #[test]
    fn checking_clears_the_failures() {
        let mut state = State::default();
        state.failed(T);
        state.failed(T + 1);
        state.checked(T + 2);
        assert_eq!(state, State { last_check: T + 2, failures: 0, failures_day: 0 });
        assert!(state.failed(T + 3));
    }
}
