//! Live + final terminal output.

use crate::aggregator::AggregateSnapshot;
use crate::histogram::PhaseScenarioKey;
use barrage_core::ErrorCategory;
use std::fmt::Write;

#[derive(Debug, Default)]
pub struct TerminalReporter;

impl TerminalReporter {
    /// Render a single live tick line.
    #[must_use]
    pub fn tick_line(
        &self,
        elapsed_s: u64,
        total_s: u64,
        phase: &str,
        rps: u64,
        snap: &AggregateSnapshot,
    ) -> String {
        let lat = snap.latency_for(None);
        let p50 = us_to_ms(lat.value_at_quantile(0.5));
        let p95 = us_to_ms(lat.value_at_quantile(0.95));
        let p99 = us_to_ms(lat.value_at_quantile(0.99));
        let total = snap.total_requests().max(1);
        let err = snap.total_errors();
        let err_pct = (err as f64 / total as f64) * 100.0;
        format!(
            "[ {elapsed_s:>3}s / {total_s:>3}s | {phase:<8} ] RPS: {rps:>5} | p50: {p50:>5.1} ms | p95: {p95:>5.1} ms | p99: {p99:>5.1} ms | err: {err_pct:>4.2}%"
        )
    }

    /// Render the final summary block (design §10.7).
    #[must_use]
    pub fn final_summary(
        &self,
        run_id: &str,
        warmup_s: u64,
        total_s: u64,
        workers: u32,
        steady_only: &AggregateSnapshot,
        all_phases: &AggregateSnapshot,
        scenarios: &[(String, u32, u16)], // (name, weight, idx)
        phase_names: &[(u16, String)],    // (phase_idx, name)
    ) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "=== barrage results ===\n");
        let _ = writeln!(out, "Run:         {run_id}");
        let _ = writeln!(
            out,
            "Duration:    {total_s:.1} s  (warmup {warmup_s} s + load {} s)",
            total_s.saturating_sub(warmup_s)
        );
        let _ = writeln!(out, "Workers:     {workers} cores\n");

        let total = all_phases.total_requests();
        let errors = all_phases.total_errors();
        let ok = total.saturating_sub(errors);
        let err_pct = if total > 0 {
            (errors as f64 / total as f64) * 100.0
        } else {
            0.0
        };
        let throughput = if total_s > 0 {
            (total as f64) / (total_s as f64)
        } else {
            0.0
        };
        let _ = writeln!(
            out,
            "Requests:    {total} total | {ok} ok | {errors} errors ({err_pct:.2}%)"
        );
        let _ = writeln!(out, "Throughput:  {throughput:.0} req/s\n");

        let lat = steady_only.latency_for(None);
        let _ = writeln!(out, "Latency (CO-corrected, steady phase):");
        for (label, q) in [
            ("p50", 0.5),
            ("p75", 0.75),
            ("p90", 0.90),
            ("p95", 0.95),
            ("p99", 0.99),
            ("p999", 0.999),
        ] {
            let _ = writeln!(
                out,
                "  {label:<5}    {:>7.1} ms",
                us_to_ms(lat.value_at_quantile(q))
            );
        }
        let _ = writeln!(out, "  max      {:>7.1} ms\n", us_to_ms(lat.max()));

        let _ = writeln!(out, "Service time (raw, steady phase):");
        let mut st = crate::histogram::new_histogram();
        for h in steady_only.service_time_us.values() {
            st.add(h).expect("compat");
        }
        for (label, q) in [("p50", 0.5), ("p99", 0.99)] {
            let _ = writeln!(
                out,
                "  {label:<5}    {:>7.1} ms",
                us_to_ms(st.value_at_quantile(q))
            );
        }
        let _ = writeln!(out);

        // Errors by category.
        let mut by_cat: Vec<(ErrorCategory, u64)> = Vec::new();
        for ((_, cat), n) in &all_phases.error_count {
            if *n == 0 {
                continue;
            }
            if let Some((_, total)) = by_cat.iter_mut().find(|(c, _)| c == cat) {
                *total += n;
            } else {
                by_cat.push((*cat, *n));
            }
        }
        if !by_cat.is_empty() {
            let _ = writeln!(out, "Errors by category:");
            by_cat.sort_by_key(|b| std::cmp::Reverse(b.1));
            for (cat, n) in &by_cat {
                let _ = writeln!(out, "  {:<20} {n:>5}", cat.as_str());
            }
            let _ = writeln!(out);
        }

        // Scenarios.
        let _ = writeln!(out, "Scenarios:");
        for (name, weight, idx) in scenarios {
            let mut count = 0_u64;
            let mut hist = crate::histogram::new_histogram();
            for (k, c) in &all_phases.request_count {
                if k.1 == *idx {
                    count += *c;
                }
            }
            for (k, h) in &all_phases.latency_us {
                if k.1 == *idx {
                    hist.add(h).expect("compat");
                }
            }
            let _ = writeln!(
                out,
                "  {name:<14}({weight:>3}%)  {count:>10} req | p99 {:.1} ms",
                us_to_ms(hist.value_at_quantile(0.99))
            );
        }
        let _ = writeln!(out);

        // Phases.
        let _ = writeln!(out, "Phases:");
        for (idx, name) in phase_names {
            let mut count = 0_u64;
            let mut hist = crate::histogram::new_histogram();
            for (k, c) in &all_phases.request_count {
                if k.0 == *idx {
                    count += *c;
                }
            }
            for (k, h) in &all_phases.latency_us {
                if k.0 == *idx {
                    hist.add(h).expect("compat");
                }
            }
            let _ = writeln!(
                out,
                "  {name:<10} reqs={count:>8}  p99 {:.1} ms",
                us_to_ms(hist.value_at_quantile(0.99))
            );
        }
        out
    }
}

fn us_to_ms(us: u64) -> f64 {
    us as f64 / 1_000.0
}

#[allow(dead_code)]
fn _used_phase_marker(_: PhaseScenarioKey) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregator::merge;
    use crate::histogram::CoreMetrics;

    #[test]
    fn tick_line_renders_known_values() {
        let mut m = CoreMetrics::new();
        for _ in 0..100 {
            m.record_request((1, 0), 1_000, 1_000, None);
        }
        let agg = merge(&[m.clone_for_snapshot()]);
        let line = TerminalReporter.tick_line(15, 90, "steady", 100, &agg);
        assert!(line.contains("steady"));
        assert!(line.contains("RPS:"));
        assert!(line.contains("p50:"));
    }

    #[test]
    fn final_summary_prints_totals_and_phases() {
        let mut m = CoreMetrics::new();
        for _ in 0..1000 {
            m.record_request((1, 0), 5_000, 5_000, None);
        }
        let snap = m.clone_for_snapshot();
        let agg = merge(&[snap]);
        let out = TerminalReporter.final_summary(
            "test-run",
            5,
            90,
            8,
            &agg,
            &agg,
            &[("get".into(), 100, 0)],
            &[(1, "steady".into())],
        );
        assert!(out.contains("Run:         test-run"));
        assert!(out.contains("steady"));
        assert!(out.contains("get"));
        assert!(out.contains("Requests:"));
    }
}
