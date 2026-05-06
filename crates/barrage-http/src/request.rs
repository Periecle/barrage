//! Request and response types.

use barrage_core::Authority;
use barrage_scenario::plan::HttpVersion;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
}

impl Method {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
        }
    }

    #[must_use]
    pub fn allows_body(self) -> bool {
        matches!(self, Self::Post | Self::Put | Self::Patch | Self::Delete)
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub authority: Authority,
    pub method: Method,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
    pub http_version: HttpVersion,
}

impl Request {
    #[must_use]
    pub fn new(authority: Authority, method: Method, path: impl Into<String>) -> Self {
        Self {
            authority,
            method,
            path: path.into(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(30),
            http_version: HttpVersion::Http1_1, // Defaulting to 1.1 for backwards compat. Update where necessary.
        }
    }

    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    #[must_use]
    pub fn body(mut self, body: Vec<u8>) -> Self {
        self.body = Some(body);
        self
    }

    #[must_use]
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }

    #[must_use]
    pub fn http_version(mut self, v: HttpVersion) -> Self {
        self.http_version = v;
        self
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Lower-cased view of headers, populated lazily for check evaluation.
    pub headers_lower: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Whether the connection can be reused (`Connection: keep-alive` and not
    /// HTTP/1.0 close).
    pub keep_alive: bool,
}

impl Response {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers_lower
            .iter()
            .find(|(n, _)| n == &lower)
            .map(|(_, v)| v.as_str())
    }
}
