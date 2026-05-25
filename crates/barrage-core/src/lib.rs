//! barrage runtime primitives.

pub mod authority;
pub mod error;
pub mod now;
pub mod phase;
pub mod rate;
pub mod shutdown;
pub mod timed;
pub mod vuser;
pub mod worker;

pub use authority::{Authority, Scheme};
pub use error::{BarrageError, ErrorCategory, Result};
pub use now::{NowFn, now_ns};
pub use phase::{Easing, Phase, PhaseId, PhaseKind, lerp, rate_at};
pub use rate::{AcquireOutcome, PollAction, TokenBucket};
pub use shutdown::ShutdownToken;
pub use timed::{TimedError, timed};
pub use vuser::{VUserContext, VUserId};
pub use worker::{ControlMsg, CoreId, WorkerCfg, WorkerCore, WorkerHandle};
