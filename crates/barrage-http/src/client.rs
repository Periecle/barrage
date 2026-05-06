//! HTTP client tying together pool, DNS, and HTTP connections.

use crate::dns::Resolver;
use crate::h1::H1Connection;
use crate::h1::conn::ConnError;
use crate::h2::H2Connection;
use crate::pool::{ConnPool, Connection, PoolCfg};
use crate::request::{Request, Response};
use barrage_core::{Authority, BarrageError, ErrorCategory};
use barrage_scenario::plan::HttpVersion;
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::rc::Rc;

#[derive(Debug)]
pub struct Client {
    pool: Rc<RefCell<ConnPool>>,
    resolver: Resolver,
    /// Resolved-once-at-startup cache, populated by the orchestrator.
    addrs: RefCell<HashMap<Authority, Vec<SocketAddr>>>,
    /// Round-robin cursor per authority.
    cursor: RefCell<HashMap<Authority, usize>>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new(PoolCfg::default())
    }
}

impl Client {
    #[must_use]
    pub fn new(pool_cfg: PoolCfg) -> Self {
        Self {
            pool: Rc::new(RefCell::new(ConnPool::new(pool_cfg))),
            resolver: Resolver::new(),
            addrs: RefCell::new(HashMap::new()),
            cursor: RefCell::new(HashMap::new()),
        }
    }

    /// Pre-resolve an authority. Done by the orchestrator at startup.
    pub fn preresolve(&self, auth: &Authority) -> Result<(), BarrageError> {
        let addrs = self.resolver.resolve(auth)?;
        self.addrs.borrow_mut().insert(auth.clone(), addrs);
        Ok(())
    }

    fn next_addr(&self, auth: &Authority) -> Result<SocketAddr, BarrageError> {
        let map = self.addrs.borrow();
        let Some(addrs) = map.get(auth) else {
            return Err(BarrageError::Config(format!(
                "no resolved addresses for {auth}; call preresolve first"
            )));
        };
        if addrs.is_empty() {
            return Err(BarrageError::Config(format!(
                "empty address list for {auth}"
            )));
        }
        let mut cursor = self.cursor.borrow_mut();
        let i = cursor.entry(auth.clone()).or_insert(0);
        let pick = addrs[*i % addrs.len()];
        *i = i.wrapping_add(1);
        Ok(pick)
    }

    /// Execute a request. Errors are categorized per the design's taxonomy
    /// (§11) so the caller can record per-category counters.
    pub async fn execute(&self, req: &Request) -> Result<Response, ExecuteError> {
        let auth = req.authority.clone();

        let from_pool = self.pool.borrow_mut().checkout(&auth);

        let mut conn = match from_pool {
            Some(c) => c,
            None => {
                let addr = self.next_addr(&auth).map_err(|e| ExecuteError {
                    category: ErrorCategory::Dns,
                    source: e,
                })?;

                match req.http_version {
                    HttpVersion::Http1_1 => {
                        let c = H1Connection::connect(addr, req.timeout)
                            .await
                            .map_err(|e| ExecuteError {
                                category: ErrorCategory::Connect,
                                source: e,
                            })?;
                        Connection::H1(c)
                    }
                    HttpVersion::Http2 | HttpVersion::Auto => {
                        // For auto, assuming H2 for MVP since we don't have ALPN negotiation yet
                        let c = H2Connection::connect(addr, req.timeout)
                            .await
                            .map_err(|e| ExecuteError {
                                category: ErrorCategory::Connect,
                                source: e,
                            })?;
                        Connection::H2(c)
                    }
                }
            }
        };

        // Send. If it fails, drop the connection (don't return to pool).
        let res = match &mut conn {
            Connection::H1(c) => c.send(req).await,
            Connection::H2(c) => c.send(req).await,
        };

        let res = match res {
            Ok(r) => r,
            Err(ConnError { category, source }) => {
                // Connection is in unknown state; let it close.
                drop(conn);
                return Err(ExecuteError { category, source });
            }
        };

        // Return to pool if reusable.
        self.pool.borrow_mut().release(auth, conn);
        Ok(res)
    }
}

#[derive(Debug)]
pub struct ExecuteError {
    pub category: ErrorCategory,
    pub source: BarrageError,
}

impl std::fmt::Display for ExecuteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.category, self.source)
    }
}
impl std::error::Error for ExecuteError {}
