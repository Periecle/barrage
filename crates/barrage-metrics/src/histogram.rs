//! Per-WorkerCore metrics with HDR histograms.
//!
//! Two histograms per (phase, scenario) bucket:
//! - `service_time_us` — raw `t(response) - t(actual_request_send)`
//! - `latency_us` — coordinated-omission-corrected via
//!   `record_correct(intended_interval_us, expected_interval_us)`
//!
//! Snapshot is `clone_for_snapshot` followed by `reset_in_place` so the
//! histogram allocation is reused, not freed.

use barrage_core::ErrorCategory;
use hdrhistogram::Histogram;
use std::collections::HashMap;

/// `(phase_idx, scenario_idx)`. Both are interned indices, fast `Hash`.
pub type PhaseScenarioKey = (u16, u16);

/// HDR bounds: 1 µs–60 s, 3 sig. fig. ⇒ ~50 KiB per histogram.
pub const HIST_LOW_US: u64 = 1;
pub const HIST_HIGH_US: u64 = 60_000_000;
pub const HIST_SIGFIG: u8 = 3;

#[must_use]
pub fn new_histogram() -> Histogram<u64> {
    Histogram::<u64>::new_with_bounds(HIST_LOW_US, HIST_HIGH_US, HIST_SIGFIG)
        .expect("hdr histogram bounds are valid")
}

#[derive(Debug, Default)]
pub struct CoreMetrics {
    pub latency_us: HashMap<PhaseScenarioKey, Histogram<u64>>,
    pub service_time_us: HashMap<PhaseScenarioKey, Histogram<u64>>,
    pub request_count: HashMap<PhaseScenarioKey, u64>,
    pub error_count: HashMap<(PhaseScenarioKey, ErrorCategory), u64>,
    pub checks_passed: HashMap<(PhaseScenarioKey, u16), u64>,
    pub checks_failed: HashMap<(PhaseScenarioKey, u16), u64>,
    pub bytes_sent: u64,
    pub bytes_received: u64,
}

impl CoreMetrics {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a successful request. `intended_interval_us` is the configured
    /// per-request interval used for coordinated-omission compensation. In
    /// closed mode, pass `None`; we then skip the correction.
    pub fn record_request(
        &mut self,
        key: PhaseScenarioKey,
        service_time_us: u64,
        intended_latency_us: u64,
        expected_interval_us: Option<u64>,
    ) {
        *self.request_count.entry(key).or_insert(0) += 1;
        let st = self
            .service_time_us
            .entry(key)
            .or_insert_with(new_histogram);
        let _ = st.record(service_time_us);

        let lat = self.latency_us.entry(key).or_insert_with(new_histogram);
        if let Some(interval) = expected_interval_us {
            let _ = lat.record_correct(intended_latency_us, interval);
        } else {
            let _ = lat.record(service_time_us);
        }
    }

    pub fn record_error(&mut self, key: PhaseScenarioKey, category: ErrorCategory) {
        *self.error_count.entry((key, category)).or_insert(0) += 1;
    }

    pub fn record_check(&mut self, key: PhaseScenarioKey, check_id: u16, passed: bool) {
        let map = if passed {
            &mut self.checks_passed
        } else {
            &mut self.checks_failed
        };
        *map.entry((key, check_id)).or_insert(0) += 1;
    }

    pub fn record_bytes(&mut self, sent: u64, received: u64) {
        self.bytes_sent = self.bytes_sent.saturating_add(sent);
        self.bytes_received = self.bytes_received.saturating_add(received);
    }

    /// Clone histograms + counters into a snapshot. The original retains its
    /// allocations.
    #[must_use]
    pub fn clone_for_snapshot(&self) -> CoreSnapshot {
        CoreSnapshot {
            latency_us: self
                .latency_us
                .iter()
                .map(|(k, h)| (*k, h.clone()))
                .collect(),
            service_time_us: self
                .service_time_us
                .iter()
                .map(|(k, h)| (*k, h.clone()))
                .collect(),
            request_count: self.request_count.clone(),
            error_count: self.error_count.clone(),
            checks_passed: self.checks_passed.clone(),
            checks_failed: self.checks_failed.clone(),
            bytes_sent: self.bytes_sent,
            bytes_received: self.bytes_received,
        }
    }

    /// Reset histograms and counters. Memory is reused, not freed.
    pub fn reset_in_place(&mut self) {
        for h in self.latency_us.values_mut() {
            h.reset();
        }
        for h in self.service_time_us.values_mut() {
            h.reset();
        }
        for v in self.request_count.values_mut() {
            *v = 0;
        }
        for v in self.error_count.values_mut() {
            *v = 0;
        }
        for v in self.checks_passed.values_mut() {
            *v = 0;
        }
        for v in self.checks_failed.values_mut() {
            *v = 0;
        }
        self.bytes_sent = 0;
        self.bytes_received = 0;
    }
}

#[derive(Debug, Default, Clone)]
pub struct CoreSnapshot {
    pub latency_us: HashMap<PhaseScenarioKey, Histogram<u64>>,
    pub service_time_us: HashMap<PhaseScenarioKey, Histogram<u64>>,
    pub request_count: HashMap<PhaseScenarioKey, u64>,
    pub error_count: HashMap<(PhaseScenarioKey, ErrorCategory), u64>,
    pub checks_passed: HashMap<(PhaseScenarioKey, u16), u64>,
    pub checks_failed: HashMap<(PhaseScenarioKey, u16), u64>,
    pub bytes_sent: u64,
    pub bytes_received: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_increments_count_and_histogram() {
        let mut m = CoreMetrics::new();
        let k: PhaseScenarioKey = (0, 0);
        m.record_request(k, 1_000, 1_000, None);
        m.record_request(k, 2_000, 2_000, None);
        assert_eq!(m.request_count[&k], 2);
        assert_eq!(m.service_time_us[&k].len(), 2);
    }

    #[test]
    fn record_correct_inflates_under_co() {
        // expected interval 1 ms; one slow event of 100 ms should backfill
        // ~100 synthetic samples for CO compensation.
        let mut m = CoreMetrics::new();
        let k: PhaseScenarioKey = (0, 0);
        m.record_request(k, 100_000, 100_000, Some(1_000));
        let lat = &m.latency_us[&k];
        // CO-corrected len should be much larger than 1.
        assert!(lat.len() >= 99, "got {}", lat.len());
    }

    #[test]
    fn snapshot_is_independent_of_subsequent_writes() {
        let mut m = CoreMetrics::new();
        let k: PhaseScenarioKey = (0, 0);
        m.record_request(k, 1_000, 1_000, None);
        let snap = m.clone_for_snapshot();
        m.record_request(k, 2_000, 2_000, None);

        assert_eq!(snap.request_count[&k], 1);
        assert_eq!(m.request_count[&k], 2);
    }

    #[test]
    fn reset_in_place_zeros_everything() {
        let mut m = CoreMetrics::new();
        let k: PhaseScenarioKey = (0, 0);
        m.record_request(k, 1_000, 1_000, None);
        m.record_error(k, ErrorCategory::TimeoutResponse);
        m.record_check(k, 0, true);
        m.record_check(k, 0, false);
        m.record_bytes(100, 200);

        m.reset_in_place();

        assert_eq!(m.request_count[&k], 0);
        assert_eq!(m.service_time_us[&k].len(), 0);
        assert_eq!(m.latency_us[&k].len(), 0);
        assert_eq!(m.error_count[&(k, ErrorCategory::TimeoutResponse)], 0);
        assert_eq!(m.checks_passed[&(k, 0)], 0);
        assert_eq!(m.checks_failed[&(k, 0)], 0);
        assert_eq!(m.bytes_sent, 0);
        assert_eq!(m.bytes_received, 0);
    }

    #[test]
    fn snapshot_total_count_conserved_across_interleaving() {
        // Simulate the design's atomic snapshot: many records with periodic
        // snapshot+reset; total events must equal sum across snapshots.
        let mut m = CoreMetrics::new();
        let k: PhaseScenarioKey = (0, 0);
        let mut snapshots = Vec::new();
        for round in 0..10 {
            for _ in 0..1000 {
                m.record_request(k, 1_000, 1_000, None);
            }
            // Snapshot + reset every round. Memory is reused.
            snapshots.push(m.clone_for_snapshot());
            m.reset_in_place();
            assert_eq!(
                m.request_count.get(&k).copied().unwrap_or(0),
                0,
                "round {round}"
            );
        }
        let total: u64 = snapshots
            .iter()
            .map(|s| s.request_count.get(&k).copied().unwrap_or(0))
            .sum();
        assert_eq!(total, 10_000);
    }
}
