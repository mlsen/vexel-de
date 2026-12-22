//! Brute-force throttle for password attempts.
//!
//! The lock screen counts wrong attempts itself instead of relying on the PAM stack: the
//! `unix_chkpwd` fallback has no delay at all, and its own PAM service runs pam_unix
//! without the fail delay (see nix/module.nix). Otherwise a keystroke injector could try
//! passwords as fast as the hash allows. After a few free attempts (typos happen) every
//! further failure blocks new attempts for a growing time.

use std::time::{Duration, Instant};

/// Wrong attempts without any waiting time.
const FREE_ATTEMPTS: u32 = 3;
const MAX_DELAY: Duration = Duration::from_secs(30);

/// Waiting time after the `failures`-th consecutive wrong attempt: 0 for the first two,
/// then 2, 4, 8, 16 and from there on 30 s.
pub fn delay_after(failures: u32) -> Duration {
    if failures < FREE_ATTEMPTS {
        return Duration::ZERO;
    }
    let exp = (failures - FREE_ATTEMPTS + 1).min(5);
    Duration::from_secs(1u64 << exp).min(MAX_DELAY)
}

#[derive(Debug, Default)]
pub struct Throttle {
    failures: u32,
    blocked_until: Option<Instant>,
}

impl Throttle {
    pub fn record_failure(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        let delay = delay_after(self.failures);
        self.blocked_until = (!delay.is_zero()).then(|| now + delay);
    }

    /// Whole seconds (rounded up) until the next attempt is allowed; `None` if one is
    /// allowed now.
    pub fn remaining_secs(&self, now: Instant) -> Option<u64> {
        let left = self.blocked_until?.checked_duration_since(now)?;
        if left.is_zero() {
            return None;
        }
        Some(left.as_millis().div_ceil(1000) as u64)
    }

    /// When [`Self::remaining_secs`] changes next (for the countdown redraw).
    pub fn next_tick(&self, now: Instant) -> Option<Instant> {
        let secs = self.remaining_secs(now)?;
        self.blocked_until?
            .checked_sub(Duration::from_secs(secs - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_attempts_are_free_then_the_delay_doubles_up_to_the_cap() {
        let delays: Vec<u64> = (1..=9).map(|n| delay_after(n).as_secs()).collect();
        assert_eq!(delays, [0, 0, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(delay_after(u32::MAX), MAX_DELAY);
    }

    #[test]
    fn blocks_after_the_third_failure_and_counts_down() {
        let t0 = Instant::now();
        let mut t = Throttle::default();
        t.record_failure(t0);
        t.record_failure(t0);
        assert_eq!(t.remaining_secs(t0), None);
        assert_eq!(t.next_tick(t0), None);

        t.record_failure(t0);
        assert_eq!(t.remaining_secs(t0), Some(2));
        // The countdown changes from 2 to 1 one second before the deadline.
        assert_eq!(t.next_tick(t0), Some(t0 + Duration::from_secs(1)));
        let later = t0 + Duration::from_millis(1000);
        assert_eq!(t.remaining_secs(later), Some(1));
        assert_eq!(t.next_tick(later), Some(t0 + Duration::from_secs(2)));
        assert_eq!(t.remaining_secs(t0 + Duration::from_secs(2)), None);

        // The block grows with every further failure.
        let t1 = t0 + Duration::from_secs(2);
        t.record_failure(t1);
        assert_eq!(t.remaining_secs(t1), Some(4));
    }
}
