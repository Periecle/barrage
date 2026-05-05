//! Orchestrator: top-level driver of the test run.

use crate::runtime::{run_worker, WorkerCfg, WorkerControl};
use barrage_core::{rate_at, BarrageError, Phase, PhaseKind, ShutdownToken};
use barrage_metrics::{
    aggregator::merge, build_json_report, CheckMeta, CoreSnapshot, JsonReport, ReportInputs,
    ScenarioMeta, TerminalReporter,
};
use barrage_http::PoolCfg;
use barrage_scenario::{ArrivalMode, ScenarioPlan, ScenarioSource, VUserCount, WorkerCount};
use crossbeam_channel::{bounded, unbounded, Sender};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const PHASE_TICK: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub(crate) struct RunOptions {
    pub plan: ScenarioPlan,
    pub shutdown: ShutdownToken,
    pub json_path_override: Option<PathBuf>,
}

#[derive(Debug)]
#[allow(dead_code)]
pub(crate) struct RunOutcome {
    pub exit_code: i32,
    pub report: JsonReport,
    pub run_id: String,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn run(opts: RunOptions) -> Result<RunOutcome, BarrageError> {
    let plan = Arc::new(opts.plan);
    let shutdown = opts.shutdown;
    let phases: Vec<Phase> = plan.phases();
    if phases.is_empty() {
        return Err(BarrageError::Config("no phases to run".into()));
    }

    // Pre-resolve once on main thread to fail fast if DNS is broken.
    {
        let resolver = barrage_http::Resolver::new();
        resolver.resolve(&plan.target)?;
    }

    let workers = match plan.load.workers {
        WorkerCount::Fixed(n) => n,
        WorkerCount::Auto => {
            let n = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
            u16::try_from(n).unwrap_or(u16::MAX)
        }
    };

    // Compute the initial RPS = first phase's starting rate.
    let initial_rps_global = phase_starting_rps(&phases[0]);
    let per_core_rps = initial_rps_global / f64::from(workers);

    // Compute initial VUsers.
    let vusers_total = match plan.load.vusers {
        VUserCount::Fixed(n) => n,
        VUserCount::Auto => match plan.load.arrival_mode {
            ArrivalMode::Closed => 100,
            ArrivalMode::Constant => {
                // Little's Law with conservative p99 estimate (50 ms).
                let est = (initial_rps_global.max(10.0) * 0.05_f64 * 1.5).ceil() as u32;
                est.max(64)
            }
        },
    };
    let per_core_vusers = vusers_total / u32::from(workers).max(1);

    let pool_cfg = PoolCfg {
        max_idle_per_authority: per_core_vusers as usize + 4, // headroom
        idle_timeout: Duration::from_secs(60),
    };

    // Channels.
    let (metrics_tx, metrics_rx) = unbounded::<(u16, CoreSnapshot)>();
    let mut control_tx_per_worker: Vec<Sender<WorkerControl>> =
        Vec::with_capacity(workers as usize);
    let mut handles: Vec<JoinHandle<barrage_core::Result<()>>> =
        Vec::with_capacity(workers as usize);

    // CPU pinning IDs for available cores; may be fewer than `workers` on
    // constrained envs.
    let core_ids = core_affinity::get_core_ids().unwrap_or_default();

    for w in 0..workers {
        let (ctx, crx) = bounded::<WorkerControl>(64);
        control_tx_per_worker.push(ctx);
        let cfg = WorkerCfg {
            core_id: w,
            plan: plan.clone(),
            initial_vusers: per_core_vusers.max(1),
            initial_rps: per_core_rps.max(0.0),
            control_rx: crx,
            pool_cfg: pool_cfg.clone(),
            metrics_tx: metrics_tx.clone(),
            shutdown: shutdown.clone(),
        };
        let pin_id = core_ids.get(usize::from(w)).copied();
        let h = std::thread::Builder::new()
            .name(format!("barrage-worker-{w}"))
            .spawn(move || {
                if let Some(id) = pin_id {
                    core_affinity::set_for_current(id);
                }
                run_worker(cfg)
            })
            .map_err(|e| BarrageError::Runtime(format!("spawn worker: {e}")))?;
        handles.push(h);
    }
    drop(metrics_tx); // we don't keep a sender; workers do.

    // Drive phases. The orchestrator drains `metrics_rx` directly so every
    // snapshot is accumulated for the final report; the latest per-core
    // snapshot also feeds the live tick line.
    let test_start = Instant::now();
    let reporter = TerminalReporter;
    let mut latest_per_core: HashMap<u16, CoreSnapshot> = HashMap::new();
    let mut all_snapshots: Vec<CoreSnapshot> = Vec::new();
    let mut steady_snapshot_idxs: Vec<usize> = Vec::new();
    let mut total_planned_secs = phases.iter().map(|p| p.duration.as_secs()).sum::<u64>();
    if total_planned_secs == 0 {
        total_planned_secs = 1;
    }

    for phase in &phases {
        // Notify all workers of phase change.
        for tx in &control_tx_per_worker {
            let _ = tx.send(WorkerControl::EnterPhase { idx: phase.id.0 });
        }
        let is_steady_kind = matches!(
            phase.kind,
            PhaseKind::Constant { .. } | PhaseKind::Ramp { .. }
        );
        let phase_start = Instant::now();
        let mut last_tick = phase_start;
        let mut last_printed_s: Option<u64> = None;
        while last_tick.duration_since(phase_start) < phase.duration {
            std::thread::sleep(PHASE_TICK);
            last_tick = Instant::now();
            if shutdown.is_triggered() {
                break;
            }
            let elapsed = last_tick.duration_since(phase_start);
            let rps_total = rate_at(phase, elapsed);
            let per_core = rps_total / f64::from(workers).max(1.0);
            for tx in &control_tx_per_worker {
                let _ = tx.send(WorkerControl::SetRate(per_core));
            }

            // Drain ALL pending snapshots: accumulate AND track latest per core.
            while let Ok((core_id, snap)) = metrics_rx.try_recv() {
                let idx = all_snapshots.len();
                if is_steady_kind {
                    steady_snapshot_idxs.push(idx);
                }
                all_snapshots.push(snap.clone());
                latest_per_core.insert(core_id, snap);
            }

            let elapsed_total_s = test_start.elapsed().as_secs();
            if last_printed_s.map_or(true, |s| elapsed_total_s > s) {
                last_printed_s = Some(elapsed_total_s);
                let snaps_vec: Vec<CoreSnapshot> = latest_per_core.values().cloned().collect();
                let agg = merge(&snaps_vec);

                // Snapshots are 500ms. Measured RPS = total in latest snapshots * 2.
                let measured_rps = agg.total_requests() * 2;
                let display_rps = if rps_total > 0.0 {
                    rps_total as u64
                } else {
                    measured_rps
                };

                let line = reporter.tick_line(
                    elapsed_total_s,
                    total_planned_secs,
                    &phase.name,
                    display_rps,
                    &agg,
                );
                eprintln!("{line}");
            }
        }

        if shutdown.is_triggered() {
            break;
        }
    }

    // Stop workers.
    for tx in &control_tx_per_worker {
        let _ = tx.send(WorkerControl::Stop);
    }
    drop(control_tx_per_worker);
    // Drain remaining snapshots from the workers' final flush + drain window.
    let drain_deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < drain_deadline {
        match metrics_rx.recv_timeout(Duration::from_millis(200)) {
            Ok((_core_id, snap)) => {
                all_snapshots.push(snap);
            }
            Err(_) => break,
        }
    }
    for h in handles {
        let _ = h.join();
    }
    let steady_snapshots: Vec<CoreSnapshot> = steady_snapshot_idxs
        .iter()
        .filter_map(|i| all_snapshots.get(*i).cloned())
        .collect();

    // Use the configured load duration (sum of stage durations; warmup is
    // recorded but not counted as load) for throughput reporting. Wall-clock
    // would include the orchestrator drain window.
    let load_duration_s: f64 = phases
        .iter()
        .filter(|p| matches!(p.kind, PhaseKind::Constant { .. } | PhaseKind::Ramp { .. }))
        .map(|p| p.duration.as_secs_f64())
        .sum();

    // Build report.
    let agg_all = merge(&all_snapshots);
    let agg_steady = if steady_snapshots.is_empty() {
        merge(&all_snapshots)
    } else {
        merge(&steady_snapshots)
    };
    let phase_names: Vec<(u16, String)> = phases.iter().map(|p| (p.id.0, p.name.clone())).collect();
    let scenarios = scenario_metas(&plan);
    let run_id = format!("{}-{}", plan.name, simple_timestamp());
    let started = "now".to_string(); // simple stamp; full RFC3339 is Phase 2
    let ended = "now".to_string();
    let duration_s = load_duration_s;
    let _ = test_start; // wall-clock retained for future detailed reports
    let inputs = ReportInputs {
        run_id: run_id.clone(),
        started_at: started,
        ended_at: ended,
        duration_s,
        steady: &agg_steady,
        all_phases: &agg_all,
        phases: &phase_names,
        scenarios: &scenarios,
        include_histograms: plan.output.include_histograms,
        exit_code: 0,
    };
    let report = build_json_report(&inputs)
        .map_err(|e| BarrageError::Runtime(format!("json build: {e}")))?;

    // Print final terminal summary.
    if plan.output.summary {
        let scn_summary: Vec<(String, u32, u16)> = scenarios
            .iter()
            .map(|s| (s.name.clone(), s.weight_pct, s.idx))
            .collect();
        let final_text = reporter.final_summary(
            &run_id,
            plan.load.warmup.as_secs(),
            duration_s as u64,
            u32::from(workers),
            &agg_steady,
            &agg_all,
            &scn_summary,
            &phase_names,
        );
        let stdout = std::io::stdout();
        let mut lock = stdout.lock();
        let _ = lock.write_all(final_text.as_bytes());
        let _ = lock.flush();
    }

    // Write JSON if requested.
    let json_target = opts
        .json_path_override
        .or_else(|| plan.output.json_path.clone());
    if let Some(path) = json_target {
        let bytes = serde_json::to_vec_pretty(&report)
            .map_err(|e| BarrageError::Runtime(format!("json serialize: {e}")))?;
        std::fs::write(&path, bytes).map_err(BarrageError::Io)?;
    }

    Ok(RunOutcome {
        exit_code: 0,
        report,
        run_id,
    })
}

fn phase_starting_rps(phase: &Phase) -> f64 {
    match phase.kind {
        PhaseKind::Warmup | PhaseKind::Drain => 0.0,
        PhaseKind::Constant { rps } => rps,
        PhaseKind::Ramp { from_rps, .. } => from_rps,
    }
}

fn scenario_metas(plan: &Arc<ScenarioPlan>) -> Vec<ScenarioMeta> {
    let ScenarioSource::Yaml(yaml) = &plan.source;
    let total_weight: u32 = (0..yaml.scenarios.len())
        .map(|_| 1_u32) // weight is encoded in alias; for display we show equal weight unless we plumb it. MVP shows raw count.
        .sum();
    let _ = total_weight;
    yaml.scenarios
        .iter()
        .enumerate()
        .map(|(i, s)| ScenarioMeta {
            idx: u16::try_from(i).unwrap_or(u16::MAX),
            name: s.name.clone(),
            weight_pct: 0, // weight % requires the original raw weights; MVP omits.
            checks: s
                .checks
                .iter()
                .map(|c| CheckMeta {
                    id: c.id.0,
                    label: c.label.clone(),
                })
                .collect(),
        })
        .collect()
}

fn simple_timestamp() -> String {
    use std::time::SystemTime;
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{secs}")
}
