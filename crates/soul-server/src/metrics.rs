//! Lightweight in-process server metrics: uptime plus `/v0` request and
//! bytes-served counters. Read via the `status` admin command.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Process-lifetime counters for the server.
pub struct Metrics {
    started: Instant,
    v0_requests: AtomicU64,
    bytes_served: AtomicU64,
}

/// A point-in-time read of [`Metrics`].
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct MetricsSnapshot {
    /// Seconds since the server started.
    pub uptime_secs: u64,
    /// Count of authenticated `/v0` media requests served.
    pub v0_requests: u64,
    /// Total bytes of track/side response bodies served.
    pub bytes_served: u64,
}

impl Metrics {
    /// Start fresh counters, stamping the start instant now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            v0_requests: AtomicU64::new(0),
            bytes_served: AtomicU64::new(0),
        }
    }
    /// Count one `/v0` media request.
    pub fn record_request(&self) {
        self.v0_requests.fetch_add(1, Ordering::Relaxed);
    }
    /// Add `n` bytes to the served total.
    pub fn record_bytes(&self, n: u64) {
        self.bytes_served.fetch_add(n, Ordering::Relaxed);
    }
    /// A consistent-enough snapshot (the counters are independent atomics; a
    /// snapshot may straddle a concurrent update by one request, which is fine
    /// for coarse operational metrics).
    #[must_use]
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            uptime_secs: self.started.elapsed().as_secs(),
            v0_requests: self.v0_requests.load(Ordering::Relaxed),
            bytes_served: self.bytes_served.load(Ordering::Relaxed),
        }
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_metrics_report_zero_counters() {
        let m = Metrics::new();
        let snap = m.snapshot();
        assert_eq!(snap.v0_requests, 0);
        assert_eq!(snap.bytes_served, 0);
    }

    #[test]
    fn record_request_and_bytes_accumulate() {
        let m = Metrics::new();
        m.record_request();
        m.record_request();
        m.record_bytes(100);
        m.record_bytes(23);
        let snap = m.snapshot();
        assert_eq!(snap.v0_requests, 2);
        assert_eq!(snap.bytes_served, 123);
    }

    #[test]
    fn default_matches_new() {
        let m = Metrics::default();
        assert_eq!(m.snapshot().v0_requests, 0);
    }
}
