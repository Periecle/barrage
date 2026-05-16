//! Lossless cross-core aggregation. Histograms merge via `Histogram::add`;
//! counters are summed.

use crate::histogram::{CoreSnapshot, PhaseScenarioKey, new_histogram};
use barrage_core::ErrorCategory;
use hdrhistogram::Histogram;
use std::collections::HashMap;

#[derive(Debug, Default)]
pub struct AggregateSnapshot {
    pub latency_us: HashMap<PhaseScenarioKey, Histogram<u64>>,
    pub service_time_us: HashMap<PhaseScenarioKey, Histogram<u64>>,
    pub request_count: HashMap<PhaseScenarioKey, u64>,
    pub error_count: HashMap<(PhaseScenarioKey, ErrorCategory), u64>,
    pub checks_passed: HashMap<(PhaseScenarioKey, u16), u64>,
    pub checks_failed: HashMap<(PhaseScenarioKey, u16), u64>,
    pub bytes_sent: u64,
    pub bytes_received: u64,
}

#[must_use]
pub fn merge(snapshots: &[CoreSnapshot]) -> AggregateSnapshot {
    let mut agg = AggregateSnapshot::default();
    for s in snapshots {
        for (k, h) in &s.latency_us {
            let dst = agg.latency_us.entry(*k).or_insert_with(new_histogram);
            dst.add(h).expect("compatible histograms");
        }
        for (k, h) in &s.service_time_us {
            let dst = agg.service_time_us.entry(*k).or_insert_with(new_histogram);
            dst.add(h).expect("compatible histograms");
        }
        for (k, c) in &s.request_count {
            *agg.request_count.entry(*k).or_insert(0) += *c;
        }
        for (k, c) in &s.error_count {
            *agg.error_count.entry(*k).or_insert(0) += *c;
        }
        for (k, c) in &s.checks_passed {
            *agg.checks_passed.entry(*k).or_insert(0) += *c;
        }
        for (k, c) in &s.checks_failed {
            *agg.checks_failed.entry(*k).or_insert(0) += *c;
        }
        agg.bytes_sent = agg.bytes_sent.saturating_add(s.bytes_sent);
        agg.bytes_received = agg.bytes_received.saturating_add(s.bytes_received);
    }
    agg
}

impl AggregateSnapshot {
    /// Sum of all per-bucket request counts.
    #[must_use]
    pub fn total_requests(&self) -> u64 {
        self.request_count.values().sum()
    }

    /// Sum of all errors across categories.
    #[must_use]
    pub fn total_errors(&self) -> u64 {
        self.error_count.values().sum()
    }

    /// Merged latency histogram across all buckets matching `phase_filter` (or
    /// all buckets if `None`).
    #[must_use]
    pub fn latency_for(&self, phase_filter: Option<u16>) -> Histogram<u64> {
        let mut h = new_histogram();
        for (k, src) in &self.latency_us {
            if phase_filter.is_some_and(|p| p != k.0) {
                continue;
            }
            h.add(src).expect("compatible");
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::histogram::CoreMetrics;

    #[test]
    fn merge_preserves_sum_of_counts() {
        let k: PhaseScenarioKey = (0, 0);
        let mut a = CoreMetrics::new();
        for _ in 0..100 {
            a.record_request(k, 1_000, 1_000, None);
        }
        let mut b = CoreMetrics::new();
        for _ in 0..200 {
            b.record_request(k, 2_000, 2_000, None);
        }
        let merged = merge(&[a.clone_for_snapshot(), b.clone_for_snapshot()]);
        assert_eq!(merged.request_count[&k], 300);
        assert_eq!(merged.service_time_us[&k].len(), 300);
    }

    #[test]
    fn merge_is_lossless_vs_single_population() {
        // Two halves of the same data produce the same histogram as one full
        // population.
        let k: PhaseScenarioKey = (0, 0);
        let mut a = CoreMetrics::new();
        let mut b = CoreMetrics::new();
        let mut full = CoreMetrics::new();
        for v in 0..1_000_u64 {
            let st = (v % 5_000) + 1; // µs
            full.record_request(k, st, st, None);
            if v % 2 == 0 {
                a.record_request(k, st, st, None);
            } else {
                b.record_request(k, st, st, None);
            }
        }
        let merged = merge(&[a.clone_for_snapshot(), b.clone_for_snapshot()]);
        let full_snap = full.clone_for_snapshot();
        for q in [0.5_f64, 0.95, 0.99, 0.999] {
            let mv = merged.service_time_us[&k].value_at_quantile(q);
            let fv = full_snap.service_time_us[&k].value_at_quantile(q);
            assert_eq!(mv, fv, "mismatch at quantile {q}");
        }
    }

    #[test]
    fn latency_for_filters_by_phase() {
        let mut m = CoreMetrics::new();
        m.record_request((0, 0), 1_000, 1_000, None);
        m.record_request((1, 0), 5_000, 5_000, None);
        m.record_request((1, 0), 5_000, 5_000, None);
        let agg = merge(&[m.clone_for_snapshot()]);
        assert_eq!(agg.latency_for(Some(0)).len(), 1);
        assert_eq!(agg.latency_for(Some(1)).len(), 2);
        assert_eq!(agg.latency_for(None).len(), 3);
    }
}
