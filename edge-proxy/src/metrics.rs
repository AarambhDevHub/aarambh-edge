//! A tiny hand-rolled Prometheus exposition. No extra crate needed for six metrics.

use std::{
    collections::BTreeMap,
    fmt::Write,
    sync::{
        Mutex,
        atomic::{AtomicI64, AtomicU64, Ordering::Relaxed},
    },
};

/// Upper bounds of the latency histogram, in seconds.
const BUCKETS: [f64; 11] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

#[derive(Default)]
pub struct Metrics {
    /// `(route, status)` -> count.
    requests: Mutex<BTreeMap<(String, u16), u64>>,
    pub rate_limited: AtomicU64,
    pub retries: AtomicU64,
    pub in_flight: AtomicI64,
    /// Non-cumulative per-bucket counts. The last slot is the `+Inf` overflow.
    buckets: [AtomicU64; 12],
    count: AtomicU64,
    sum_micros: AtomicU64,
}

impl Metrics {
    pub fn observe(&self, route: &str, status: u16, seconds: f64) {
        *self.requests.lock().expect("metrics lock").entry((route.to_string(), status)).or_insert(0) += 1;
        let slot = BUCKETS.iter().position(|bound| seconds <= *bound).unwrap_or(BUCKETS.len());
        self.buckets[slot].fetch_add(1, Relaxed);
        self.count.fetch_add(1, Relaxed);
        self.sum_micros.fetch_add((seconds * 1_000_000.0) as u64, Relaxed);
    }

    /// `backends` is `(service, addr, healthy)`.
    pub fn render(&self, lane: &str, table_version: u64, backends: &[(String, String, bool)]) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# HELP edge_requests_total Requests handled, by route and status.");
        let _ = writeln!(out, "# TYPE edge_requests_total counter");
        for ((route, status), n) in self.requests.lock().expect("metrics lock").iter() {
            let _ = writeln!(
                out,
                "edge_requests_total{{lane=\"{lane}\",route=\"{route}\",status=\"{status}\"}} {n}"
            );
        }
        let _ = writeln!(out, "# TYPE edge_rate_limited_total counter");
        let _ =
            writeln!(out, "edge_rate_limited_total{{lane=\"{lane}\"}} {}", self.rate_limited.load(Relaxed));
        let _ = writeln!(out, "# TYPE edge_upstream_retries_total counter");
        let _ =
            writeln!(out, "edge_upstream_retries_total{{lane=\"{lane}\"}} {}", self.retries.load(Relaxed));
        let _ = writeln!(out, "# TYPE edge_in_flight gauge");
        let _ = writeln!(out, "edge_in_flight{{lane=\"{lane}\"}} {}", self.in_flight.load(Relaxed));
        let _ = writeln!(out, "# TYPE edge_route_table_version gauge");
        let _ = writeln!(out, "edge_route_table_version{{lane=\"{lane}\"}} {table_version}");

        let _ = writeln!(out, "# TYPE edge_request_duration_seconds histogram");
        let mut cumulative = 0;
        for (i, bound) in BUCKETS.iter().enumerate() {
            cumulative += self.buckets[i].load(Relaxed);
            let _ = writeln!(
                out,
                "edge_request_duration_seconds_bucket{{lane=\"{lane}\",le=\"{bound}\"}} {cumulative}"
            );
        }
        cumulative += self.buckets[BUCKETS.len()].load(Relaxed);
        let _ =
            writeln!(out, "edge_request_duration_seconds_bucket{{lane=\"{lane}\",le=\"+Inf\"}} {cumulative}");
        let _ = writeln!(
            out,
            "edge_request_duration_seconds_sum{{lane=\"{lane}\"}} {}",
            self.sum_micros.load(Relaxed) as f64 / 1_000_000.0
        );
        let _ = writeln!(
            out,
            "edge_request_duration_seconds_count{{lane=\"{lane}\"}} {}",
            self.count.load(Relaxed)
        );

        let _ = writeln!(out, "# TYPE edge_backend_up gauge");
        for (service, addr, healthy) in backends {
            let _ = writeln!(
                out,
                "edge_backend_up{{lane=\"{lane}\",service=\"{service}\",addr=\"{addr}\"}} {}",
                u8::from(*healthy)
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_counters_histogram_and_backends() {
        let m = Metrics::default();
        m.observe("orders-svc", 200, 0.004);
        m.observe("orders-svc", 200, 0.2);
        m.observe("orders-svc", 504, 12.0);
        m.rate_limited.fetch_add(2, Relaxed);
        let text = m.render("api", 7, &[("orders-svc".into(), "127.0.0.1:9101".into(), true)]);
        assert!(
            text.contains("edge_requests_total{lane=\"api\",route=\"orders-svc\",status=\"200\"} 2"),
            "{text}"
        );
        assert!(text.contains("status=\"504\"} 1"));
        assert!(text.contains("edge_rate_limited_total{lane=\"api\"} 2"));
        assert!(text.contains("le=\"0.005\"} 1"), "{text}");
        assert!(text.contains("le=\"0.25\"} 2"));
        assert!(text.contains("le=\"+Inf\"} 3"));
        assert!(text.contains("edge_request_duration_seconds_count{lane=\"api\"} 3"));
        assert!(text.contains("edge_route_table_version{lane=\"api\"} 7"));
        assert!(
            text.contains("edge_backend_up{lane=\"api\",service=\"orders-svc\",addr=\"127.0.0.1:9101\"} 1")
        );
    }
}
