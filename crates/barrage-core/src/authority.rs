//! `Authority = (scheme, host, port)`. The granularity at which connections
//! are pooled (design §3.3, §7.1).

use crate::error::BarrageError;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
    Http,
    Https,
}

impl Scheme {
    #[must_use]
    pub fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

impl fmt::Display for Scheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Authority {
    pub scheme: Scheme,
    pub host: String,
    pub port: u16,
}

impl Authority {
    pub fn parse(s: &str) -> Result<Self, BarrageError> {
        let url = url::Url::parse(s).map_err(|e| BarrageError::Authority(format!("{s}: {e}")))?;
        let scheme = match url.scheme() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            other => {
                return Err(BarrageError::Authority(format!(
                    "unsupported scheme `{other}` (only http/https)"
                )));
            }
        };
        let host = url
            .host_str()
            .ok_or_else(|| BarrageError::Authority(format!("{s}: missing host")))?
            .to_string();
        let port = url
            .port_or_known_default()
            .ok_or_else(|| BarrageError::Authority(format!("{s}: missing port")))?;
        Ok(Self { scheme, host, port })
    }
}

impl fmt::Display for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}:{}", self.scheme, self.host, self.port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_with_explicit_port() {
        let a = Authority::parse("http://example.com:8080").unwrap();
        assert_eq!(a.scheme, Scheme::Http);
        assert_eq!(a.host, "example.com");
        assert_eq!(a.port, 8080);
    }

    #[test]
    fn parses_https_default_port() {
        let a = Authority::parse("https://example.com").unwrap();
        assert_eq!(a.scheme, Scheme::Https);
        assert_eq!(a.port, 443);
    }

    #[test]
    fn parses_http_default_port() {
        let a = Authority::parse("http://example.com/path").unwrap();
        assert_eq!(a.scheme, Scheme::Http);
        assert_eq!(a.port, 80);
    }

    #[test]
    fn rejects_unsupported_scheme() {
        let e = Authority::parse("ftp://example.com").unwrap_err();
        assert!(e.to_string().contains("unsupported scheme"));
    }

    #[test]
    fn rejects_missing_host() {
        // Bare path without scheme parses as a relative URL fragment which is
        // not absolute; url::Url::parse rejects it.
        Authority::parse("/path").unwrap_err();
    }

    #[test]
    fn display_round_trips() {
        let a = Authority::parse("http://example.com:8080").unwrap();
        assert_eq!(a.to_string(), "http://example.com:8080");
    }

    #[test]
    fn distinct_authorities_are_distinct_keys() {
        use std::collections::HashSet;
        let mut s = HashSet::new();
        s.insert(Authority::parse("http://a.example.com").unwrap());
        s.insert(Authority::parse("https://a.example.com").unwrap());
        s.insert(Authority::parse("http://a.example.com:81").unwrap());
        assert_eq!(s.len(), 3);
    }
}
