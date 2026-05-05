//! DNS resolution — MVP slip from the design (§7.2): blocking `std::net`
//! resolution at startup, cached, no TTL refresh.
//!
//! Acceptable because:
//! - Targets are typically a single Authority known at YAML load time.
//! - Resolution happens on the orchestrator (main) thread, not on a Monoio
//!   worker, so it does not stall the hot path.
//! - Phase 2 swaps this out for `hickory-resolver` running on a side runtime.

use barrage_core::{Authority, BarrageError};
use std::net::{SocketAddr, ToSocketAddrs};

#[derive(Debug, Default)]
pub struct Resolver;

impl Resolver {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    pub fn resolve(&self, authority: &Authority) -> Result<Vec<SocketAddr>, BarrageError> {
        let host_port = format!("{}:{}", authority.host, authority.port);
        let addrs: Vec<SocketAddr> = host_port
            .to_socket_addrs()
            .map_err(BarrageError::Io)?
            .collect();
        if addrs.is_empty() {
            return Err(BarrageError::Config(format!(
                "no addresses resolved for {authority}"
            )));
        }
        Ok(addrs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_localhost_v4_literal() {
        let auth = Authority::parse("http://127.0.0.1:1234").unwrap();
        let addrs = Resolver::new().resolve(&auth).unwrap();
        assert!(addrs.iter().any(|a| a.is_ipv4() && a.port() == 1234));
    }
}
