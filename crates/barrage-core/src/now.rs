//! Monotonic time, baselined to a process-static `Instant`.
//!
//! `now_ns()` returns nanoseconds since the first call to it (or a static
//! initialiser). Wall-clock-independent. Cheap on Linux (VDSO `CLOCK_MONOTONIC`).

use std::sync::OnceLock;
use std::time::Instant;

static EPOCH: OnceLock<Instant> = OnceLock::new();

#[must_use]
pub fn now_ns() -> u64 {
    let epoch = EPOCH.get_or_init(Instant::now);
    let elapsed = epoch.elapsed();
    let secs = elapsed.as_secs() as u128;
    let extra = u128::from(elapsed.subsec_nanos());
    let ns = secs.saturating_mul(1_000_000_000).saturating_add(extra);
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// A function pointer used by primitives that want a substitutable clock for
/// unit tests. Real code passes `now_ns`; tests pass a closure backed by an
/// `Rc<Cell<u64>>`.
pub type NowFn = fn() -> u64;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_ns_is_monotonic() {
        let a = now_ns();
        let b = now_ns();
        assert!(b >= a);
    }

    #[test]
    fn now_ns_reaches_nonzero_after_a_short_sleep() {
        let a = now_ns();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = now_ns();
        assert!(b > a);
        assert!(b - a >= 1_500_000); // >= 1.5 ms in ns
    }
}
