//! Versioned JSON output (design §10.8).
//!
//! `schema_version` is semver-strict. Minor bumps add fields, major bumps
//! break consumers.

use crate::aggregator::AggregateSnapshot;
use crate::encoding::{ENCODING_TAG, encode};
use crate::histogram::new_histogram;
use barrage_core::ErrorCategory;
use serde::Serialize;
use std::collections::BTreeMap;

pub const JSON_SCHEMA_VERSION: &str = "1.0.0";

#[derive(Debug, Serialize)]
pub struct JsonReport {
    pub schema_version: String,
    pub tool: ToolMeta,
    pub run: RunMeta,
    pub summary: Summary,
    pub phases: Vec<PhaseStat>,
    pub scenarios: Vec<ScenarioStat>,
    pub errors: BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub histograms: Option<Histograms>,
    pub exit_code: i32,
}

#[derive(Debug, Serialize)]
pub struct ToolMeta {
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RunMeta {
    pub id: String,
    pub started_at: String,
    pub ended_at: String,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub duration_s: f64,
    pub requests_total: u64,
    pub requests_ok: u64,
    pub errors_total: u64,
    pub throughput_rps: f64,
    pub latency_us: PercentileBucket,
    pub service_time_us: PercentileBucket,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct PercentileBucket {
    pub p50: u64,
    pub p90: u64,
    pub p95: u64,
    pub p99: u64,
    pub p999: u64,
    pub max: u64,
}

#[derive(Debug, Serialize)]
pub struct PhaseStat {
    pub name: String,
    pub idx: u16,
    pub requests: u64,
    pub latency_us: PercentileBucket,
}

#[derive(Debug, Serialize)]
pub struct ScenarioStat {
    pub name: String,
    pub idx: u16,
    pub weight_pct: u32,
    pub requests: u64,
    pub latency_us: PercentileBucket,
    pub checks: Vec<CheckStat>,
}

#[derive(Debug, Serialize)]
pub struct CheckStat {
    pub id: u16,
    pub label: String,
    pub passed: u64,
    pub failed: u64,
}

#[derive(Debug, Serialize)]
pub struct Histograms {
    pub encoding: String,
    pub overall_latency_us: String,
    pub overall_service_time_us: String,
    pub per_phase: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct ReportInputs<'a> {
    pub run_id: String,
    pub started_at: String,
    pub ended_at: String,
    pub duration_s: f64,
    pub steady: &'a AggregateSnapshot,
    pub all_phases: &'a AggregateSnapshot,
    pub phases: &'a [(u16, String)],
    pub scenarios: &'a [ScenarioMeta],
    pub include_histograms: bool,
    pub exit_code: i32,
}

#[derive(Debug, Clone)]
pub struct ScenarioMeta {
    pub idx: u16,
    pub name: String,
    pub weight_pct: u32,
    pub checks: Vec<CheckMeta>,
}

#[derive(Debug, Clone)]
pub struct CheckMeta {
    pub id: u16,
    pub label: String,
}

#[allow(clippy::missing_errors_doc)]
pub fn build(inputs: &ReportInputs<'_>) -> Result<JsonReport, crate::encoding::EncodingError> {
    let summary = build_summary(inputs.duration_s, inputs.steady, inputs.all_phases);

    let mut phase_stats = Vec::new();
    for (idx, name) in inputs.phases {
        let mut hist = new_histogram();
        let mut count = 0_u64;
        for (k, h) in &inputs.all_phases.latency_us {
            if k.0 == *idx {
                hist.add(h).expect("compat");
            }
        }
        for (k, c) in &inputs.all_phases.request_count {
            if k.0 == *idx {
                count += *c;
            }
        }
        phase_stats.push(PhaseStat {
            name: name.clone(),
            idx: *idx,
            requests: count,
            latency_us: percentiles(&hist),
        });
    }

    let mut scenario_stats = Vec::new();
    for sc in inputs.scenarios {
        let mut hist = new_histogram();
        let mut count = 0_u64;
        for (k, h) in &inputs.all_phases.latency_us {
            if k.1 == sc.idx {
                hist.add(h).expect("compat");
            }
        }
        for (k, c) in &inputs.all_phases.request_count {
            if k.1 == sc.idx {
                count += *c;
            }
        }
        let mut checks = Vec::new();
        for cm in &sc.checks {
            let mut passed = 0_u64;
            let mut failed = 0_u64;
            for ((k, cid), n) in &inputs.all_phases.checks_passed {
                if k.1 == sc.idx && *cid == cm.id {
                    passed += *n;
                }
            }
            for ((k, cid), n) in &inputs.all_phases.checks_failed {
                if k.1 == sc.idx && *cid == cm.id {
                    failed += *n;
                }
            }
            checks.push(CheckStat {
                id: cm.id,
                label: cm.label.clone(),
                passed,
                failed,
            });
        }
        scenario_stats.push(ScenarioStat {
            name: sc.name.clone(),
            idx: sc.idx,
            weight_pct: sc.weight_pct,
            requests: count,
            latency_us: percentiles(&hist),
            checks,
        });
    }

    let mut errors = BTreeMap::new();
    for ((_, cat), n) in &inputs.all_phases.error_count {
        if *n == 0 {
            continue;
        }
        *errors.entry(cat.as_str().to_string()).or_insert(0) += *n;
    }
    let _ = ErrorCategory::Cancelled; // import-used marker

    let histograms = if inputs.include_histograms {
        let mut overall_lat = new_histogram();
        for h in inputs.all_phases.latency_us.values() {
            overall_lat.add(h).expect("compat");
        }
        let mut overall_st = new_histogram();
        for h in inputs.all_phases.service_time_us.values() {
            overall_st.add(h).expect("compat");
        }
        let mut per_phase = BTreeMap::new();
        for (idx, name) in inputs.phases {
            let mut h = new_histogram();
            for (k, src) in &inputs.all_phases.latency_us {
                if k.0 == *idx {
                    h.add(src).expect("compat");
                }
            }
            per_phase.insert(name.clone(), encode(&h)?);
        }
        Some(Histograms {
            encoding: ENCODING_TAG.into(),
            overall_latency_us: encode(&overall_lat)?,
            overall_service_time_us: encode(&overall_st)?,
            per_phase,
        })
    } else {
        None
    };

    Ok(JsonReport {
        schema_version: JSON_SCHEMA_VERSION.into(),
        tool: ToolMeta {
            name: "barrage".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            commit: option_env!("BARRAGE_COMMIT").map(String::from),
        },
        run: RunMeta {
            id: inputs.run_id.clone(),
            started_at: inputs.started_at.clone(),
            ended_at: inputs.ended_at.clone(),
        },
        summary,
        phases: phase_stats,
        scenarios: scenario_stats,
        errors,
        histograms,
        exit_code: inputs.exit_code,
    })
}

fn build_summary(
    duration_s: f64,
    steady: &AggregateSnapshot,
    all_phases: &AggregateSnapshot,
) -> Summary {
    let total = all_phases.total_requests();
    let errors = all_phases.total_errors();
    let ok = total.saturating_sub(errors);
    let throughput = if duration_s > 0.0 {
        (total as f64) / duration_s
    } else {
        0.0
    };
    let mut lat = new_histogram();
    for h in steady.latency_us.values() {
        lat.add(h).expect("compat");
    }
    let mut st = new_histogram();
    for h in steady.service_time_us.values() {
        st.add(h).expect("compat");
    }
    Summary {
        duration_s,
        requests_total: total,
        requests_ok: ok,
        errors_total: errors,
        throughput_rps: throughput,
        latency_us: percentiles(&lat),
        service_time_us: percentiles(&st),
    }
}

fn percentiles(h: &hdrhistogram::Histogram<u64>) -> PercentileBucket {
    PercentileBucket {
        p50: h.value_at_quantile(0.5),
        p90: h.value_at_quantile(0.9),
        p95: h.value_at_quantile(0.95),
        p99: h.value_at_quantile(0.99),
        p999: h.value_at_quantile(0.999),
        max: h.max(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregator::merge;
    use crate::histogram::CoreMetrics;

    fn snap_with_n(n: u64) -> AggregateSnapshot {
        let mut m = CoreMetrics::new();
        for v in 0..n {
            m.record_request((1, 0), 1_000 + v, 1_000 + v, None);
        }
        merge(&[m.clone_for_snapshot()])
    }

    #[test]
    fn schema_version_is_correct() {
        let agg = snap_with_n(10);
        let inputs = ReportInputs {
            run_id: "x".into(),
            started_at: "now".into(),
            ended_at: "now+1".into(),
            duration_s: 1.0,
            steady: &agg,
            all_phases: &agg,
            phases: &[(1, "steady".into())],
            scenarios: &[],
            include_histograms: false,
            exit_code: 0,
        };
        let r = build(&inputs).unwrap();
        assert_eq!(r.schema_version, "1.0.0");
        assert!(r.histograms.is_none());
    }

    #[test]
    fn summary_counts_match() {
        let agg = snap_with_n(123);
        let inputs = ReportInputs {
            run_id: "x".into(),
            started_at: "now".into(),
            ended_at: "now+1".into(),
            duration_s: 1.0,
            steady: &agg,
            all_phases: &agg,
            phases: &[(1, "steady".into())],
            scenarios: &[],
            include_histograms: false,
            exit_code: 0,
        };
        let r = build(&inputs).unwrap();
        assert_eq!(r.summary.requests_total, 123);
        assert_eq!(r.summary.requests_ok, 123);
        assert_eq!(r.summary.errors_total, 0);
    }

    #[test]
    fn histograms_block_present_when_requested() {
        let agg = snap_with_n(50);
        let inputs = ReportInputs {
            run_id: "x".into(),
            started_at: "now".into(),
            ended_at: "now+1".into(),
            duration_s: 1.0,
            steady: &agg,
            all_phases: &agg,
            phases: &[(1, "steady".into())],
            scenarios: &[],
            include_histograms: true,
            exit_code: 0,
        };
        let r = build(&inputs).unwrap();
        let h = r.histograms.unwrap();
        assert_eq!(h.encoding, ENCODING_TAG);
        assert!(!h.overall_latency_us.is_empty());
    }
}
