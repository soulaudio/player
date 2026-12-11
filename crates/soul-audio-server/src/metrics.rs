//! Lightweight in-process server metrics: uptime, `/v0` request and bytes-served
//! counters, and overall HTTP response/in-flight counters. Read as a point-in-
//! time snapshot by the `status` admin command, and rendered as Prometheus text
//! by the opt-in `/metrics` endpoint.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Process-lifetime counters for the server.
pub struct Metrics {
    started: Instant,
    v0_requests: AtomicU64,
    bytes_served: AtomicU64,
    /// HTTP responses by status class (`2xx`,`3xx`,`4xx`,`5xx`), all endpoints.
    responses: [AtomicU64; 4],
    /// Requests currently being served (incremented on entry, decremented on
    /// response, including on panic via a drop guard in the middleware).
    in_flight: AtomicU64,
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
            responses: [
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ],
            in_flight: AtomicU64::new(0),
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
    /// Count one finished HTTP response by its status code (any endpoint). A
    /// status outside `200..=599` is ignored (handlers never emit `1xx`).
    pub fn record_response(&self, status: u16) {
        if let Some(bucket) = (status / 100).checked_sub(2)
            && let Some(counter) = self.responses.get(bucket as usize)
        {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }
    /// Mark a request as entering the handler; returns a guard that decrements
    /// the in-flight gauge when dropped (so it is balanced even on panic).
    #[must_use]
    pub fn enter(&self) -> InFlightGuard<'_> {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        InFlightGuard { metrics: self }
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

    /// Render the Prometheus text exposition for `/metrics`. `version` and
    /// `index_version` are stamped as a `build_info` label and an index gauge.
    #[must_use]
    pub fn render_prometheus(&self, version: &str, index_version: u64) -> String {
        let snap = self.snapshot();
        let in_flight = self.in_flight.load(Ordering::Relaxed);
        let classes = ["2xx", "3xx", "4xx", "5xx"];
        let mut out = String::with_capacity(1024);

        out.push_str("# HELP soul_audio_server_build_info Server build information.\n");
        out.push_str("# TYPE soul_audio_server_build_info gauge\n");
        out.push_str(&format!(
            "soul_audio_server_build_info{{version=\"{version}\"}} 1\n"
        ));

        out.push_str("# HELP soul_audio_server_uptime_seconds Seconds since the server started.\n");
        out.push_str("# TYPE soul_audio_server_uptime_seconds gauge\n");
        out.push_str(&format!(
            "soul_audio_server_uptime_seconds {}\n",
            snap.uptime_secs
        ));

        out.push_str("# HELP soul_audio_server_index_version Current catalog index version.\n");
        out.push_str("# TYPE soul_audio_server_index_version gauge\n");
        out.push_str(&format!(
            "soul_audio_server_index_version {index_version}\n"
        ));

        out.push_str(
            "# HELP soul_audio_server_v0_requests_total Authenticated /v0 media requests served.\n",
        );
        out.push_str("# TYPE soul_audio_server_v0_requests_total counter\n");
        out.push_str(&format!(
            "soul_audio_server_v0_requests_total {}\n",
            snap.v0_requests
        ));

        out.push_str(
            "# HELP soul_audio_server_bytes_served_total Bytes of media/side response bodies served.\n",
        );
        out.push_str("# TYPE soul_audio_server_bytes_served_total counter\n");
        out.push_str(&format!(
            "soul_audio_server_bytes_served_total {}\n",
            snap.bytes_served
        ));

        out.push_str(
            "# HELP soul_audio_server_http_responses_total HTTP responses by status class.\n",
        );
        out.push_str("# TYPE soul_audio_server_http_responses_total counter\n");
        for (i, class) in classes.iter().enumerate() {
            let n = self.responses[i].load(Ordering::Relaxed);
            out.push_str(&format!(
                "soul_audio_server_http_responses_total{{status=\"{class}\"}} {n}\n"
            ));
        }

        out.push_str(
            "# HELP soul_audio_server_http_requests_in_flight Requests currently being served.\n",
        );
        out.push_str("# TYPE soul_audio_server_http_requests_in_flight gauge\n");
        out.push_str(&format!(
            "soul_audio_server_http_requests_in_flight {in_flight}\n"
        ));

        out
    }
}

/// Decrements the in-flight gauge when dropped. Held for a request's lifetime.
pub struct InFlightGuard<'a> {
    metrics: &'a Metrics,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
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
    fn responses_bucket_by_status_class_and_render() {
        let m = Metrics::new();
        m.record_response(200);
        m.record_response(204);
        m.record_response(404);
        m.record_response(503);
        m.record_response(100); // ignored: not 2xx..=5xx
        let text = m.render_prometheus("9.9.9", 7);
        assert!(text.contains("soul_audio_server_http_responses_total{status=\"2xx\"} 2"));
        assert!(text.contains("soul_audio_server_http_responses_total{status=\"4xx\"} 1"));
        assert!(text.contains("soul_audio_server_http_responses_total{status=\"5xx\"} 1"));
        assert!(text.contains("soul_audio_server_build_info{version=\"9.9.9\"} 1"));
        assert!(text.contains("soul_audio_server_index_version 7"));
    }

    #[test]
    fn in_flight_guard_balances() {
        let m = Metrics::new();
        {
            let _g1 = m.enter();
            let _g2 = m.enter();
            assert_eq!(m.in_flight.load(Ordering::Relaxed), 2);
        }
        assert_eq!(m.in_flight.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn default_matches_new() {
        let m = Metrics::default();
        assert_eq!(m.snapshot().v0_requests, 0);
    }
}
