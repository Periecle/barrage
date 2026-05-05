//! Error types shared across the workspace.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, BarrageError>;

#[derive(Debug, Error)]
pub enum BarrageError {
    #[error("config error: {0}")]
    Config(String),
    #[error("runtime error: {0}")]
    Runtime(String),
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid authority: {0}")]
    Authority(String),
    #[error("shutdown")]
    Shutdown,
}

/// Per the design document §11: every failed request maps to exactly one
/// category. `Cancelled` is reserved for in-flight requests interrupted by
/// shutdown and is not counted as an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCategory {
    Dns,
    Connect,
    TlsHandshake,
    RequestWrite,
    ResponseRead,
    Protocol,
    TimeoutRequest,
    TimeoutResponse,
    Http4xx,
    Http5xx,
    BodyTooLarge,
    Cancelled,
}

impl ErrorCategory {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::Connect => "connect",
            Self::TlsHandshake => "tls_handshake",
            Self::RequestWrite => "request_write",
            Self::ResponseRead => "response_read",
            Self::Protocol => "protocol",
            Self::TimeoutRequest => "timeout_request",
            Self::TimeoutResponse => "timeout_response",
            Self::Http4xx => "http_4xx",
            Self::Http5xx => "http_5xx",
            Self::BodyTooLarge => "body_too_large",
            Self::Cancelled => "cancelled",
        }
    }
}

impl std::fmt::Display for ErrorCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_category_is_round_trip_via_string() {
        for c in [
            ErrorCategory::Dns,
            ErrorCategory::Connect,
            ErrorCategory::TlsHandshake,
            ErrorCategory::RequestWrite,
            ErrorCategory::ResponseRead,
            ErrorCategory::Protocol,
            ErrorCategory::TimeoutRequest,
            ErrorCategory::TimeoutResponse,
            ErrorCategory::Http4xx,
            ErrorCategory::Http5xx,
            ErrorCategory::BodyTooLarge,
            ErrorCategory::Cancelled,
        ] {
            // Round-trip-ish: ensure as_str matches Display.
            assert_eq!(c.as_str(), c.to_string());
        }
    }

    #[test]
    fn config_error_message_contains_input() {
        let e = BarrageError::Config("missing field".into());
        assert!(e.to_string().contains("missing field"));
    }
}
