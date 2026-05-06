//! HTTP/1.1 client + per-core connection pool + DNS for barrage.

pub mod client;
pub mod dns;
pub mod h1;
pub mod h2;
pub mod pool;
pub mod request;

pub use client::{Client, ExecuteError};
pub use dns::Resolver;
pub use h1::H1Connection;
pub use h2::H2Connection;
pub use pool::{ConnPool, PoolCfg};
pub use request::{Method, Request, Response};
