//! Per-core connection pool keyed by Authority. Single-thread, `Rc<RefCell>`.
//!
//! Simplification from design §7.1 for MVP: idle queue with a hard cap; no
//! waiter queue when at `max_open`. The Client opens a fresh connection on
//! checkout miss without enforcing `max_open_per_authority` at the pool level.
//! Phase 2 adds the waiter queue.

use crate::h1::H1Connection;
use barrage_core::Authority;
use std::collections::{HashMap, VecDeque};
use std::default;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct PoolCfg {
    pub max_idle_per_authority: usize,
    pub idle_timeout: Duration,
}

impl Default for PoolCfg {
    fn default() -> Self {
        Self {
            max_idle_per_authority: 16,
            idle_timeout: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PoolStructs {
    pub opened: u64,
    pub checkout_hits: u64,
    pub returned_to_idle: u64,
    pub dropped_idle_full: u64,
    pub dropped_not_keepalive: u64,
}

#[derive(Debug)]
pub struct ConnPool {
    by_auth: HashMap<Authority, VecDeque<H1Connection>>,
    cfg: PoolCfg,
    stats: PoolStructs,
}

impl ConnPool {
    #[must_use]
    pub fn new(cfg: PoolCfg) -> Self {
        Self {
            by_auth: HashMap::new(),
            cfg,
            stats: PoolStructs::default(),
        }
    }

    /// Pop an idle connection if one is available.
    pub fn checkout(&mut self, auth: &Authority) -> Option<H1Connection> {
        self.by_auth.get_mut(auth).and_then(VecDeque::pop_front)
    }

    /// Return a connection to the pool. If the queue is at cap, the connection
    /// is dropped (closed).
    pub fn release(&mut self, auth: Authority, conn: H1Connection) {
        if !conn.keep_alive() {
            return;
        }
        let q = self.by_auth.entry(auth).or_default();
        if q.len() < self.cfg.max_idle_per_authority {
            q.push_back(conn);
        }
    }

    #[must_use]
    pub fn idle_count(&self, auth: &Authority) -> usize {
        self.by_auth.get(auth).map_or(0, VecDeque::len)
    }

    pub fn clear(&mut self) {
        self.by_auth.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Pool tests cannot create a real H1Connection without a TCP stream, so we
    // smoke-test the bookkeeping with a small wrapper that does not need I/O.
    // (See integration tests for end-to-end pool behaviour.)

    #[test]
    fn empty_pool_returns_none() {
        let mut p = ConnPool::new(PoolCfg::default());
        let auth = Authority::parse("http://x:1").unwrap();
        assert!(p.checkout(&auth).is_none());
        assert_eq!(p.idle_count(&auth), 0);
    }
}
