//! WorkerCore: one OS thread, one Monoio runtime, owning its VUsers.
//!
//! Architecture: monoio's `block_on` future does not get timer wakeups while
//! many spawned I/O tasks are active (observed on monoio 0.2.x with the
//! `legacy` driver). To work around this, the worker spawns three classes of
//! tasks and `block_on` awaits the control task to completion:
//!
//! - VUser tasks (one per VUser): rate gate → http → record
//! - Snapshot task (one per worker): periodic `clone_for_snapshot` + push
//! - Control task (one per worker): drains the control channel, sets local
//!   shutdown on `Stop`/`Drain`, waits a 1 s drain window before returning

use crate::runtime::vuser::{vuser_loop, VUserShared};
use barrage_core::{ShutdownToken, TokenBucket};
use barrage_http::{Client, PoolCfg};
use barrage_metrics::{CoreMetrics, CoreSnapshot};
use barrage_scenario::ScenarioPlan;
use crossbeam_channel::{Receiver, Sender};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const CONTROL_TICK: Duration = Duration::from_millis(50);
const BURST_FACTOR: f64 = 0.1;

#[derive(Debug)]
#[allow(dead_code)] // SetVUsers + Drain are wired in Phase 2.
pub(crate) enum WorkerControl {
    /// Update the per-core RPS target (already divided by core count).
    SetRate(f64),
    /// Enter a new phase. Histograms bucket by phase index.
    EnterPhase { idx: u16 },
    /// Spawn or despawn VUsers to reach `target`.
    SetVUsers(u32),
    /// Stop accepting new iterations; finish in-flight.
    Drain,
    /// Stop now.
    Stop,
}

#[derive(Debug)]
pub(crate) struct WorkerCfg {
    pub core_id: u16,
    pub plan: Arc<ScenarioPlan>,
    pub initial_vusers: u32,
    pub initial_rps: f64,
    pub pool_cfg: PoolCfg,
    pub control_rx: Receiver<WorkerControl>,
    pub metrics_tx: Sender<(u16, CoreSnapshot)>,
    pub shutdown: ShutdownToken,
}

pub(crate) fn run_worker(cfg: WorkerCfg) -> barrage_core::Result<()> {
    let mut rt = monoio::RuntimeBuilder::<monoio::IoUringDriver>::new()
        .enable_timer()
        .build()
        .map_err(|e| barrage_core::BarrageError::Runtime(format!("monoio runtime: {e}")))?;
    rt.block_on(async move { run_worker_async(cfg).await });
    Ok(())
}

async fn run_worker_async(cfg: WorkerCfg) {
    let WorkerCfg {
        core_id,
        plan,
        initial_vusers,
        initial_rps,
        pool_cfg,
        control_rx,
        metrics_tx,
        shutdown,
    } = cfg;

    let client = Rc::new(Client::new(pool_cfg));
    if let Err(e) = client.preresolve(&plan.target) {
        tracing::error!("worker {core_id}: preresolve failed: {e}");
        return;
    }

    let metrics: Rc<RefCell<CoreMetrics>> = Rc::new(RefCell::new(CoreMetrics::new()));
    let bucket: Rc<RefCell<TokenBucket>> = Rc::new(RefCell::new(TokenBucket::new(
        initial_rps,
        BURST_FACTOR,
        barrage_core::now_ns(),
    )));
    let phase_idx: Rc<Cell<u16>> = Rc::new(Cell::new(0));
    let current_rps: Rc<Cell<f64>> = Rc::new(Cell::new(initial_rps));
    let local_shutdown: Rc<Cell<bool>> = Rc::new(Cell::new(false));

    let shared = Rc::new(VUserShared {
        plan: plan.clone(),
        client: client.clone(),
        metrics: metrics.clone(),
        bucket: bucket.clone(),
        phase_idx: phase_idx.clone(),
        current_rps: current_rps.clone(),
        local_shutdown: local_shutdown.clone(),
    });

    // Spawn VUsers.
    for vid in 0..initial_vusers {
        monoio::spawn(vuser_loop(shared.clone(), core_id, vid));
    }

    // Spawn Snapshot Task.
    monoio::spawn(snapshot_task(
        core_id,
        metrics.clone(),
        metrics_tx.clone(),
        local_shutdown.clone(),
    ));

    // Control task is the body of `block_on`. It tolerates the legacy-driver
    // timer flakiness by being short — VUsers do the heavy lifting (including
    // snapshots).
    control_task(
        core_id,
        shared,
        metrics,
        bucket,
        local_shutdown,
        control_rx,
        metrics_tx,
        shutdown,
        initial_vusers,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn control_task(
    core_id: u16,
    shared: Rc<VUserShared>,
    metrics: Rc<RefCell<CoreMetrics>>,
    bucket: Rc<RefCell<TokenBucket>>,
    local_shutdown: Rc<Cell<bool>>,
    control_rx: Receiver<WorkerControl>,
    metrics_tx: Sender<(u16, CoreSnapshot)>,
    shutdown: ShutdownToken,
    mut spawned: u32,
) {
    loop {
        monoio::time::sleep(CONTROL_TICK).await;
        let mut should_stop = false;
        while let Ok(msg) = control_rx.try_recv() {
            match msg {
                WorkerControl::SetRate(rps) => {
                    shared.current_rps.set(rps);
                    bucket
                        .borrow_mut()
                        .set_rate(rps, BURST_FACTOR, barrage_core::now_ns());
                }
                WorkerControl::EnterPhase { idx } => {
                    shared.phase_idx.set(idx);
                }
                WorkerControl::SetVUsers(target) => {
                    while spawned < target {
                        monoio::spawn(vuser_loop(shared.clone(), core_id, spawned));
                        spawned += 1;
                    }
                }
                WorkerControl::Drain => {
                    local_shutdown.set(true);
                }
                WorkerControl::Stop => {
                    should_stop = true;
                    break;
                }
            }
        }
        if should_stop || shutdown.is_triggered() {
            local_shutdown.set(true);
            break;
        }
    }

    // Drain window: 1 s for in-flight HTTP requests to finish.
    monoio::time::sleep(Duration::from_secs(1)).await;

    // Final snapshot.
    let snap = {
        let mut m = metrics.borrow_mut();
        let s = m.clone_for_snapshot();
        m.reset_in_place();
        s
    };
    let _ = metrics_tx.try_send((core_id, snap));
}

async fn snapshot_task(
    core_id: u16,
    metrics: Rc<RefCell<CoreMetrics>>,
    metrics_tx: Sender<(u16, CoreSnapshot)>,
    local_shutdown: Rc<Cell<bool>>,
) {
    let interval = Duration::from_millis(500);
    while !local_shutdown.get() {
        monoio::time::sleep(interval).await;
        if local_shutdown.get() {
            break;
        }
        let snap = {
            let mut m = metrics.borrow_mut();
            let s = m.clone_for_snapshot();
            m.reset_in_place();
            s
        };
        if metrics_tx.try_send((core_id, snap)).is_err() {
            break; // receiver dropped
        }
    }
}

