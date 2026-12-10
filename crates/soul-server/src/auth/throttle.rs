//! Per-IP throttle for repeated failed logins.
//!
//! Credential verification uses Argon2id (deliberately slow), which makes
//! online password guessing expensive per attempt, but nothing stopped an
//! attacker from simply making a great many attempts. This caps the number of
//! *failed* `POST /authorize` attempts from one source IP within a sliding
//! window; past the cap, further attempts are rejected (`429`) WITHOUT running
//! the verify, so the cost of a guess campaign no longer scales with the
//! server's willingness to keep checking.
//!
//! Keyed by the peer IP, so one source's attempts never lock out another user
//! (a per-username lockout would let an attacker deny a victim service by
//! spamming their name). A successful login clears the IP's record, so a user
//! who simply mistyped a few times is not penalized on the next correct try.
//!
//! Note: behind a reverse proxy every request carries the proxy's IP, so all
//! clients would share one bucket. A deployment that fronts the server with a
//! proxy should rate-limit at the proxy; parsing `X-Forwarded-For` here would
//! be trivially spoofable without a trusted-proxy allowlist, so we don't.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

/// Failed attempts from one IP allowed within [`WINDOW_SECS`] before further
/// attempts are throttled.
const MAX_FAILURES: usize = 10;

/// Sliding window (seconds) over which failures are counted. Five minutes: a
/// human who fat-fingers a password a few times recovers quickly, while a
/// guessing campaign is held to [`MAX_FAILURES`] tries per window.
const WINDOW_SECS: u64 = 300;

/// Upper bound on the number of distinct source IPs tracked at once. Entries
/// are normally reclaimed lazily (an IP is dropped the next time it is seen and
/// found expired), but an attacker spraying one-shot failures from a great many
/// addresses, trivial over IPv6, where a single routed /64 is an effectively
/// unlimited pool, would never revisit them, so those entries would accumulate
/// without bound. When the map grows past this, [`LoginThrottle::record_failure`]
/// does a full sweep of every expired entry, capping memory. Sized generously
/// so the sweep is rare in normal operation.
const MAX_TRACKED_IPS: usize = 100_000;

/// Tracks recent failed-login timestamps per source IP.
#[derive(Default)]
pub struct LoginThrottle {
    failures: Mutex<HashMap<IpAddr, Vec<u64>>>,
}

impl LoginThrottle {
    /// An empty throttle with no recorded failures.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, Vec<u64>>> {
        // A poisoned lock (a prior panic while held) still carries valid state
        // for a best-effort throttle; recover rather than propagate.
        self.failures.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether an attempt from `ip` is currently allowed: fewer than
    /// [`MAX_FAILURES`] failures recorded in the trailing [`WINDOW_SECS`].
    /// Expired timestamps are pruned as a side effect (bounding memory).
    pub fn allowed(&self, ip: IpAddr, now: u64) -> bool {
        let mut map = self.lock();
        match map.get_mut(&ip) {
            Some(times) => {
                times.retain(|&t| now.saturating_sub(t) < WINDOW_SECS);
                if times.is_empty() {
                    map.remove(&ip);
                    true
                } else {
                    times.len() < MAX_FAILURES
                }
            }
            None => true,
        }
    }

    /// Record a failed attempt from `ip` (pruning expired entries first).
    pub fn record_failure(&self, ip: IpAddr, now: u64) {
        let mut map = self.lock();
        {
            let times = map.entry(ip).or_default();
            times.retain(|&t| now.saturating_sub(t) < WINDOW_SECS);
            times.push(now);
        }
        // Bound memory: lazy per-IP pruning never reclaims an address that is
        // seen once and never again, so once the map is large, sweep out every
        // entry whose failures have all aged out. An attacker can hold at most
        // `MAX_TRACKED_IPS` live entries (those still inside the window); stale
        // ones can no longer accumulate past that.
        if map.len() > MAX_TRACKED_IPS {
            map.retain(|_, times| {
                times.retain(|&t| now.saturating_sub(t) < WINDOW_SECS);
                !times.is_empty()
            });
        }
    }

    /// Atomically check-and-reserve an attempt slot for `ip`: if fewer than
    /// [`MAX_FAILURES`] attempts are recorded in the window, record THIS attempt
    /// now (before the slow Argon2 verify runs) and return `true`; otherwise
    /// return `false` without recording. The caller MUST [`clear`](Self::clear)
    /// on success so a legitimate login does not count against the window.
    ///
    /// Recording up front, under the same lock as the check, is what makes a
    /// concurrent burst safe: with the old check-then-act pattern (`allowed`
    /// before the verify, `record_failure` after), hundreds of simultaneous
    /// requests all read the same pre-attempt count, all sail past the gate, and
    /// all spawn an Argon2 verify before any of them records a failure, so the
    /// per-IP cap was defeated and the box could be driven to OOM. Here the
    /// (N+1)th in-flight attempt past the cap is rejected immediately.
    pub fn try_begin(&self, ip: IpAddr, now: u64) -> bool {
        let mut map = self.lock();
        let times = map.entry(ip).or_default();
        times.retain(|&t| now.saturating_sub(t) < WINDOW_SECS);
        if times.len() >= MAX_FAILURES {
            return false;
        }
        times.push(now);
        // Same memory bound as `record_failure`: an attacker spraying one-shot
        // attempts from many addresses can't accumulate stale entries past the cap.
        if map.len() > MAX_TRACKED_IPS {
            map.retain(|_, times| {
                times.retain(|&t| now.saturating_sub(t) < WINDOW_SECS);
                !times.is_empty()
            });
        }
        true
    }

    /// Forget an IP's failures (called on a successful login).
    pub fn clear(&self, ip: IpAddr) {
        self.lock().remove(&ip);
    }

    /// Test-only: how many distinct IPs are currently tracked.
    #[cfg(test)]
    fn tracked_ips(&self) -> usize {
        self.lock().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, n])
    }

    #[test]
    fn allows_up_to_the_limit_then_throttles() {
        let t = LoginThrottle::new();
        let now = 1_000;
        let addr = ip(1);

        // The first MAX_FAILURES attempts are each allowed before they fail.
        for _ in 0..MAX_FAILURES {
            assert!(t.allowed(addr, now), "attempts under the cap are allowed");
            t.record_failure(addr, now);
        }
        // Having recorded MAX_FAILURES failures, the next attempt is throttled.
        assert!(
            !t.allowed(addr, now),
            "an IP over the failure cap is throttled"
        );
    }

    #[test]
    fn try_begin_reserves_up_front_so_a_concurrent_burst_cannot_exceed_the_cap() {
        let t = LoginThrottle::new();
        let now = 1_000;
        let addr = ip(1);

        // Simulate a burst that all arrives before any verify finishes: with the
        // old allowed()-then-record pattern every one of these would pass, because
        // none records until it completes. try_begin records up front, so exactly
        // MAX_FAILURES are admitted and the rest are rejected immediately.
        let admitted = (0..MAX_FAILURES * 5)
            .filter(|_| t.try_begin(addr, now))
            .count();
        assert_eq!(
            admitted, MAX_FAILURES,
            "a concurrent burst is capped at MAX_FAILURES, not the burst size"
        );
        assert!(!t.try_begin(addr, now), "further attempts stay rejected");

        // A success clears the pessimistic record, so the IP recovers.
        t.clear(addr);
        assert!(t.try_begin(addr, now), "a cleared IP can begin again");
    }

    #[test]
    fn failures_age_out_of_the_window() {
        let t = LoginThrottle::new();
        let addr = ip(2);
        let start = 1_000;
        for _ in 0..MAX_FAILURES {
            t.record_failure(addr, start);
        }
        assert!(!t.allowed(addr, start), "throttled right after the burst");
        // Once the whole window has elapsed, the old failures are pruned.
        assert!(
            t.allowed(addr, start + WINDOW_SECS + 1),
            "the IP is allowed again after its failures age out"
        );
    }

    #[test]
    fn different_ips_are_independent() {
        let t = LoginThrottle::new();
        let now = 1_000;
        let attacker = ip(3);
        for _ in 0..MAX_FAILURES {
            t.record_failure(attacker, now);
        }
        assert!(!t.allowed(attacker, now), "the attacker IP is throttled");
        assert!(
            t.allowed(ip(4), now),
            "a different IP is unaffected (no cross-IP lockout)"
        );
    }

    #[test]
    fn the_tracked_map_is_swept_when_it_grows_past_the_cap() {
        use std::net::Ipv6Addr;

        let t = LoginThrottle::new();
        let start = 1_000;
        // Many distinct one-shot failures, each from a unique IPv6 address, just
        // past the tracking cap. One-shot means the attacker never revisits an
        // address, so the lazy per-IP pruning would never reclaim these.
        for n in 0..=(MAX_TRACKED_IPS as u128) {
            t.record_failure(IpAddr::from(Ipv6Addr::from(n)), start);
        }

        // Once the whole window has elapsed, one more failure triggers the full
        // sweep, which reclaims every now-expired entry rather than letting them
        // accumulate without bound.
        let later = start + WINDOW_SECS + 1;
        t.record_failure(IpAddr::from(Ipv6Addr::from(u128::MAX)), later);
        assert!(
            t.tracked_ips() <= 2,
            "the sweep must reclaim expired entries once the map grows past the cap (got {})",
            t.tracked_ips()
        );
    }

    #[test]
    fn a_success_clears_the_record() {
        let t = LoginThrottle::new();
        let now = 1_000;
        let addr = ip(5);
        for _ in 0..MAX_FAILURES {
            t.record_failure(addr, now);
        }
        assert!(!t.allowed(addr, now));
        t.clear(addr);
        assert!(
            t.allowed(addr, now),
            "a successful login clears the IP's failure history"
        );
    }
}
