//! Runtime: per-thread WorkerCore + per-VUser loop.
//!
//! Lives in `barrage-cli` because it depends on the http / scenario / metrics
//! crates that themselves build on barrage-core; placing it here keeps the
//! workspace acyclic.

pub(crate) mod vuser;
pub(crate) mod worker;

pub(crate) use worker::{run_worker, WorkerCfg, WorkerControl};
