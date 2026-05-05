//! `WorkerCore`: one OS thread, one Monoio runtime, owning its VUsers and
//! connection pool. The body of `run` is wired in step 6 once the http /
//! scenario / metrics crates are in place.

use crate::shutdown::ShutdownToken;
use crossbeam_channel::{Receiver, Sender};

#[derive(Debug)]
pub enum ControlMsg {
    /// Set the bucket rate (per-core RPS).
    SetRate(f64),
    /// Enter a new phase index. Bucketing key for histograms.
    EnterPhase { phase_idx: u16 },
    /// Aggregator wants the latest snapshot.
    SnapshotRequest,
    /// Stop accepting new work; finish in-flight requests.
    Drain,
    /// Hard stop.
    Stop,
}

/// Identifies a WorkerCore for telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CoreId(pub u16);

/// Configuration handed to a WorkerCore at spawn time.
#[derive(Debug)]
pub struct WorkerCfg {
    pub core_id: CoreId,
    pub control_rx: Receiver<ControlMsg>,
    pub shutdown: ShutdownToken,
}

/// Thin holder. The actual run-loop body is implemented in step 6.
#[derive(Debug)]
pub struct WorkerCore {
    pub cfg: WorkerCfg,
}

impl WorkerCore {
    #[must_use]
    pub fn new(cfg: WorkerCfg) -> Self {
        Self { cfg }
    }
}

/// Channels held by the orchestrator for one worker.
#[derive(Debug)]
pub struct WorkerHandle {
    pub core_id: CoreId,
    pub control_tx: Sender<ControlMsg>,
    pub join: std::thread::JoinHandle<crate::error::Result<()>>,
}
