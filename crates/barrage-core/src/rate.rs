//! Per-core token bucket (design §8.1).
//!
//! Two-layer API:
//! - [`TokenBucket::poll_acquire`] is synchronous and takes the current ns;
//!   tests use it with a fake clock.
//! - [`TokenBucket::acquire`] is async and uses real `now_ns` + `monoio::time::sleep`.

use crate::now::now_ns;
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub struct TokenBucket {
    tokens: f64,
    max_tokens: f64,
    refill_per_ns: f64,
    last_refill_ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcquireOutcome {
    /// Token was available; `intended_at_ns` equals "now".
    Immediate { intended_at_ns: u64 },
    /// Caller had to sleep `wait_ns` before consuming.
    Slept { intended_at_ns: u64 },
}

impl AcquireOutcome {
    #[must_use]
    pub fn intended_at_ns(self) -> u64 {
        match self {
            Self::Immediate { intended_at_ns } | Self::Slept { intended_at_ns } => intended_at_ns,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollAction {
    Now,
    SleepFor(u64),
}

impl TokenBucket {
    /// Build a bucket from `rps` (events per second) with `burst_factor` =
    /// fraction of one second's worth of tokens kept as burst capacity (default
    /// 0.1 in design §8.1).
    #[must_use]
    pub fn new(rps: f64, burst_factor: f64, now_ns: u64) -> Self {
        assert!(rps >= 0.0, "rps must be non-negative");
        assert!(burst_factor >= 0.0, "burst_factor must be non-negative");
        let max_tokens = (rps * burst_factor).max(1.0);
        let refill_per_ns = rps / 1_000_000_000.0;
        Self {
            tokens: max_tokens, // start with full burst
            max_tokens,
            refill_per_ns,
            last_refill_ns: now_ns,
        }
    }

    /// Switch to a new rate. Existing tokens are kept (capped at the new max).
    pub fn set_rate(&mut self, rps: f64, burst_factor: f64, now_ns: u64) {
        self.refill(now_ns);
        self.max_tokens = (rps * burst_factor).max(1.0);
        self.refill_per_ns = rps / 1_000_000_000.0;
        if self.tokens > self.max_tokens {
            self.tokens = self.max_tokens;
        }
    }

    fn refill(&mut self, now_ns: u64) {
        let elapsed = now_ns.saturating_sub(self.last_refill_ns) as f64;
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_ns).min(self.max_tokens);
            self.last_refill_ns = now_ns;
        }
    }

    /// Synchronous poll. Either returns `Now` (token consumed, `intended_at_ns
    /// = now_ns`) or `SleepFor(ns)` with the schedule timestamp the caller
    /// should treat as the intended dispatch instant.
    pub fn poll_acquire(&mut self, now_ns: u64) -> (PollAction, u64) {
        self.refill(now_ns);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return (PollAction::Now, now_ns);
        }
        let need = 1.0 - self.tokens;
        let wait_ns = (need / self.refill_per_ns).ceil() as u64;
        let intended_at_ns = self.last_refill_ns.saturating_add(wait_ns);
        // Reserve the token AND advance the schedule pointer so that
        // subsequent polls (whether or not the caller actually slept) see the
        // next slot. Without this, consecutive empty polls would all compute
        // the same intended_at_ns.
        self.tokens = 0.0;
        self.last_refill_ns = intended_at_ns;
        (PollAction::SleepFor(wait_ns), intended_at_ns)
    }

    /// Async wrapper used on the hot path. Sleeps via Monoio's timer if needed.
    pub async fn acquire(&mut self) -> AcquireOutcome {
        let (action, intended_at_ns) = self.poll_acquire(now_ns());
        match action {
            PollAction::Now => AcquireOutcome::Immediate { intended_at_ns },
            PollAction::SleepFor(ns) => {
                monoio::time::sleep(Duration::from_nanos(ns)).await;
                AcquireOutcome::Slept { intended_at_ns }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_token_is_immediate_due_to_burst() {
        let mut b = TokenBucket::new(1000.0, 0.1, 0);
        let (action, intended) = b.poll_acquire(0);
        assert_eq!(action, PollAction::Now);
        assert_eq!(intended, 0);
    }

    #[test]
    fn drains_burst_then_paces() {
        let rps = 100.0;
        let burst = 0.1; // 10 tokens
        let mut b = TokenBucket::new(rps, burst, 0);
        // Take all burst tokens.
        for _ in 0..10 {
            assert_eq!(b.poll_acquire(0).0, PollAction::Now);
        }
        // Now we must wait. Refill_per_ns = 100/1e9 = 1e-7. To get 1 token, ~1e7 ns = 10 ms.
        let (action, intended) = b.poll_acquire(0);
        match action {
            PollAction::SleepFor(ns) => {
                // 10 ms ± 1 ns rounding.
                assert!((9_999_999..=10_000_000).contains(&ns), "wait was {ns} ns");
            }
            PollAction::Now => panic!("expected to sleep after burst exhausted"),
        }
        assert_eq!(intended, 10_000_000);
    }

    #[test]
    fn refill_progresses_with_time() {
        let mut b = TokenBucket::new(1000.0, 0.001, 0); // burst floored to 1
                                                        // Burst = 1 token, drain it.
        assert_eq!(b.poll_acquire(0).0, PollAction::Now);
        // 2 ms later, expect ~2 tokens-worth of refill (capped at 1 by max).
        // Wait — max_tokens = max(1, rps * burst) = max(1, 1.0) = 1.
        // So even after long elapsed we only have 1.
        let (action, _) = b.poll_acquire(2_000_000);
        assert_eq!(action, PollAction::Now);
        let (action2, _) = b.poll_acquire(2_000_000);
        // Only one token regenerated; second call must wait.
        match action2 {
            PollAction::SleepFor(_) => {}
            PollAction::Now => panic!("expected wait, max_tokens caps refill"),
        }
    }

    #[test]
    fn intended_at_uses_schedule_not_wall_clock() {
        // RPS = 1: one token per second.
        let mut b = TokenBucket::new(1.0, 0.001, 0);
        // Burst is 1; take it.
        assert_eq!(b.poll_acquire(0).0, PollAction::Now);
        // Ask immediately again. The schedule says we'd dispatch at t = 1s.
        let (_, intended) = b.poll_acquire(0);
        assert_eq!(intended, 1_000_000_000);
    }

    #[test]
    fn set_rate_caps_existing_tokens() {
        let mut b = TokenBucket::new(1000.0, 0.1, 0);
        // Refill to full at t=1s.
        b.refill(1_000_000_000);
        // Drop to 1 rps.
        b.set_rate(1.0, 0.001, 1_000_000_000);
        // max_tokens is now 1; existing tokens were capped.
        assert!(b.tokens <= 1.0 + 1e-9);
    }

    #[test]
    fn intended_at_advances_across_calls() {
        let mut b = TokenBucket::new(10.0, 0.001, 0); // max=1, refill 1e-8/ns
        let (_, t0) = b.poll_acquire(0);
        let (_, t1) = b.poll_acquire(0);
        let (_, t2) = b.poll_acquire(0);
        assert_eq!(t0, 0);
        // After consuming the burst, schedule advances by 100 ms each.
        assert!(t1 > t0);
        assert!(t2 > t1);
        assert!((t2 - t1) >= 99_999_999);
    }
}
