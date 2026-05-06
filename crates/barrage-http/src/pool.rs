//! Per-core connection pool keyed by Authority. Single-thread, `Rc<RefCell>`.
//!
//! Simplification from design §7.1 for MVP: idle queue with a hard cap; no
//! waiter queue when at `max_open`. The Client opens a fresh connection on
//! checkout miss without enforcing `max_open_per_authority` at the pool level.
//! Phase 2 adds the waiter queue.

use crate::h1::H1Connection;
use crate::h2::H2Connection;
use barrage_core::Authority;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

#[derive(Debug)]
pub enum Connection {
    H1(H1Connection),
    H2(H2Connection),
}

impl Connection {
    #[must_use]
    pub fn keep_alive(&self) -> bool {
        match self {
            Self::H1(conn) => conn.keep_alive(),
            Self::H2(conn) => conn.keep_alive(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PoolCfg {
    pub max_idle_per_authority: usize,
    pub idle_timeout: Duration,
}

impl Default for PoolCfg {
    fn default() -> Self {
        Self {
            max_idle_per_authority: 16,
            idle_timeout: Duration::from_mins(1),
        }
    }
}

#[derive(Debug)]
pub struct ConnPool {
    by_auth: HashMap<Authority, VecDeque<Connection>>,
    h2_conns: HashMap<Authority, H2Connection>,
    cfg: PoolCfg,
}

impl ConnPool {
    #[must_use]
    pub fn new(cfg: PoolCfg) -> Self {
        Self {
            by_auth: HashMap::new(),
            h2_conns: HashMap::new(),
            cfg,
        }
    }

    /// Pop an idle connection if one is available. For H2 it clones the existing connection.
    pub fn checkout(&mut self, auth: &Authority) -> Option<Connection> {
        if let Some(h2_conn) = self.h2_conns.get(auth) {
            if h2_conn.keep_alive() {
                return Some(Connection::H2(h2_conn.clone()));
            }
            self.h2_conns.remove(auth);
        }
        self.by_auth.get_mut(auth).and_then(VecDeque::pop_front)
    }

    /// Return a connection to the pool. If the queue is at cap, the connection
    /// is dropped (closed).
    pub fn release(&mut self, auth: Authority, conn: Connection) {
        if !conn.keep_alive() {
            return;
        }

        match conn {
            Connection::H2(h2_conn) => {
                self.h2_conns.insert(auth, h2_conn);
            }
            Connection::H1(h1_conn) => {
                let q = self.by_auth.entry(auth).or_default();
                if q.len() < self.cfg.max_idle_per_authority {
                    q.push_back(Connection::H1(h1_conn));
                }
            }
        }
    }

    #[must_use]
    pub fn idle_count(&self, auth: &Authority) -> usize {
        let mut count = self.by_auth.get(auth).map_or(0, VecDeque::len);
        if self.h2_conns.contains_key(auth) {
            count += 1;
        }
        count
    }

    pub fn clear(&mut self) {
        self.by_auth.clear();
        self.h2_conns.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Pool tests cannot create a real Connection without a TCP stream, so we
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
