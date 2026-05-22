//! HTTP/1.1 request serialiser and response parser. No I/O — pure byte work.

use crate::request::{Method, Request, Response};
use barrage_core::BarrageError;
use std::io::Write as _;

/// Serialize `req` into `into`. Caller passes a cleared buffer.
pub fn serialize_request(req: &Request, into: &mut Vec<u8>) -> Result<(), BarrageError> {
    let host_header = format!("{}:{}", req.authority.host, req.authority.port);
    write!(into, "{} {} HTTP/1.1\r\n", req.method.as_str(), req.path)
        .map_err(|e| BarrageError::Runtime(format!("serialize: {e}")))?;
    write!(into, "Host: {host_header}\r\n")
        .map_err(|e| BarrageError::Runtime(format!("serialize: {e}")))?;

    let mut has_connection = false;
    let mut has_content_length = false;
    let mut has_user_agent = false;
    let mut has_accept = false;

    for (name, value) in &req.headers {
        if name.eq_ignore_ascii_case("host") {
            // The user can override Host but we already wrote our own; skip.
            continue;
        }
        if name.eq_ignore_ascii_case("connection") {
            has_connection = true;
        }
        if name.eq_ignore_ascii_case("content-length") {
            has_content_length = true;
        }
        if name.eq_ignore_ascii_case("user-agent") {
            has_user_agent = true;
        }
        if name.eq_ignore_ascii_case("accept") {
            has_accept = true;
        }
        write!(into, "{name}: {value}\r\n")
            .map_err(|e| BarrageError::Runtime(format!("serialize: {e}")))?;
    }
    if !has_user_agent {
        into.extend_from_slice(b"User-Agent: barrage/");
        into.extend_from_slice(env!("CARGO_PKG_VERSION").as_bytes());
        into.extend_from_slice(b"\r\n");
    }
    if !has_accept {
        into.extend_from_slice(b"Accept: */*\r\n");
    }
    if !has_connection {
        into.extend_from_slice(b"Connection: keep-alive\r\n");
    }
    if !has_content_length && req.method.allows_body() {
        let len = req.body.as_ref().map_or(0, Vec::len);
        write!(into, "Content-Length: {len}\r\n")
            .map_err(|e| BarrageError::Runtime(format!("serialize: {e}")))?;
    }
    into.extend_from_slice(b"\r\n");
    if let Some(body) = &req.body {
        into.extend_from_slice(body);
    }
    Ok(())
}

/// Outcome of parsing the headers portion.
#[derive(Debug)]
pub enum HeadersParse {
    /// More bytes needed.
    Partial,
    /// Headers parsed; `body_offset` is the byte index where body bytes begin
    /// (or where the next response starts on a keep-alive pipeline — we do not
    /// pipeline, so always one response per stream cycle).
    Complete {
        status: u16,
        headers: Vec<(String, String)>,
        body_offset: usize,
        body_layout: BodyLayout,
        keep_alive: bool,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum BodyLayout {
    /// Read exactly `n` bytes.
    ContentLength(u64),
    /// Read `0\r\n\r\n`-terminated chunks.
    Chunked,
    /// HTTP/1.0 close-delimited (or `Connection: close`).
    UntilClose,
    /// `HEAD`/204/304 — no body.
    None,
}

#[allow(clippy::too_many_lines)]
pub fn parse_headers(buf: &[u8], request_method: Method) -> Result<HeadersParse, BarrageError> {
    let mut storage = [httparse::EMPTY_HEADER; 64];
    let mut resp = httparse::Response::new(&mut storage);
    match resp.parse(buf) {
        Ok(httparse::Status::Partial) => Ok(HeadersParse::Partial),
        Err(e) => Err(BarrageError::Runtime(format!("response parse: {e}"))),
        Ok(httparse::Status::Complete(n)) => {
            let status = resp
                .code
                .ok_or_else(|| BarrageError::Runtime("response missing status".into()))?;
            let headers: Vec<(String, String)> = resp
                .headers
                .iter()
                .filter(|h| !h.name.is_empty())
                .map(|h| {
                    (
                        h.name.to_string(),
                        std::str::from_utf8(h.value).unwrap_or("").to_string(),
                    )
                })
                .collect();

            let mut content_length: Option<u64> = None;
            let mut chunked = false;
            let mut connection_close = false;
            for (name, value) in &headers {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse::<u64>().ok();
                } else if name.eq_ignore_ascii_case("transfer-encoding") {
                    // Bolt: Allocation-free search. Avoids allocating a String for to_ascii_lowercase().
                    if value
                        .as_bytes()
                        .windows(7)
                        .any(|w| w.eq_ignore_ascii_case(b"chunked"))
                    {
                        chunked = true;
                    }
                } else if name.eq_ignore_ascii_case("connection")
                    // Bolt: Allocation-free search. Avoids allocating a String for to_ascii_lowercase().
                    && value
                        .as_bytes()
                        .windows(5)
                        .any(|w| w.eq_ignore_ascii_case(b"close"))
                {
                    connection_close = true;
                }
            }

            let no_body = matches!(status, 204 | 304) || matches!(request_method, Method::Head);
            let body_layout = if no_body {
                BodyLayout::None
            } else if chunked {
                BodyLayout::Chunked
            } else if let Some(n) = content_length {
                BodyLayout::ContentLength(n)
            } else if connection_close {
                BodyLayout::UntilClose
            } else {
                BodyLayout::ContentLength(0)
            };

            let keep_alive = !connection_close;

            Ok(HeadersParse::Complete {
                status,
                headers,
                body_offset: n,
                body_layout,
                keep_alive,
            })
        }
    }
}

/// Outcome of parsing one chunk size line.
#[derive(Debug)]
pub enum ChunkParse {
    Partial,
    Complete { header_len: usize, size: u64 },
}

pub fn parse_chunk_header(buf: &[u8]) -> Result<ChunkParse, BarrageError> {
    match httparse::parse_chunk_size(buf) {
        Err(e) => Err(BarrageError::Runtime(format!("chunk parse: {e:?}"))),
        Ok(httparse::Status::Partial) => Ok(ChunkParse::Partial),
        Ok(httparse::Status::Complete((header_len, size))) => {
            Ok(ChunkParse::Complete { header_len, size })
        }
    }
}

/// Build a `Response` from raw status/headers/body.
#[must_use]
pub fn build_response(
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    keep_alive: bool,
) -> Response {
    Response {
        status,
        headers,
        body,
        keep_alive,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use barrage_core::Authority;

    #[test]
    fn serialize_get_minimal() {
        let auth = Authority::parse("http://example.com:8080").unwrap();
        let req = Request::new(auth, Method::Get, "/foo");
        let mut buf = Vec::new();
        serialize_request(&req, &mut buf).unwrap();
        let s = std::str::from_utf8(&buf).unwrap();
        assert!(s.starts_with("GET /foo HTTP/1.1\r\n"));
        assert!(s.contains("Host: example.com:8080\r\n"));
        assert!(s.contains("User-Agent: barrage/"));
        assert!(s.contains("Connection: keep-alive\r\n"));
        assert!(s.ends_with("\r\n\r\n"));
    }

    #[test]
    fn serialize_post_with_body_sets_length() {
        let auth = Authority::parse("http://x:1").unwrap();
        let req = Request::new(auth, Method::Post, "/")
            .header("Content-Type", "application/json")
            .body(b"{\"k\":1}".to_vec());
        let mut buf = Vec::new();
        serialize_request(&req, &mut buf).unwrap();
        let s = std::str::from_utf8(&buf).unwrap();
        assert!(s.contains("Content-Length: 7\r\n"));
        assert!(s.ends_with("{\"k\":1}"));
    }

    #[test]
    fn parse_simple_response() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nOK";
        let parsed = parse_headers(raw, Method::Get).unwrap();
        match parsed {
            HeadersParse::Complete {
                status,
                headers,
                body_offset,
                body_layout,
                keep_alive,
            } => {
                assert_eq!(status, 200);
                assert!(keep_alive);
                assert!(matches!(body_layout, BodyLayout::ContentLength(2)));
                assert_eq!(&raw[body_offset..], b"OK");
                assert!(
                    headers
                        .iter()
                        .any(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                );
            }
            HeadersParse::Partial => panic!("expected complete"),
        }
    }

    #[test]
    fn parse_chunked_response_marks_layout() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        match parse_headers(raw, Method::Get).unwrap() {
            HeadersParse::Complete { body_layout, .. } => {
                assert!(matches!(body_layout, BodyLayout::Chunked));
            }
            HeadersParse::Partial => panic!(),
        }
    }

    #[test]
    fn parse_partial_returns_partial() {
        let raw = b"HTTP/1.1 200 O";
        assert!(matches!(
            parse_headers(raw, Method::Get).unwrap(),
            HeadersParse::Partial
        ));
    }

    #[test]
    fn parse_chunk_header_works() {
        let chunk = b"a\r\n0123456789\r\n";
        match parse_chunk_header(chunk).unwrap() {
            ChunkParse::Complete { header_len, size } => {
                assert_eq!(size, 10);
                assert_eq!(&chunk[header_len..header_len + 10], b"0123456789");
            }
            ChunkParse::Partial => panic!(),
        }
    }

    #[test]
    fn parse_204_has_no_body() {
        let raw = b"HTTP/1.1 204 No Content\r\n\r\n";
        match parse_headers(raw, Method::Get).unwrap() {
            HeadersParse::Complete { body_layout, .. } => {
                assert!(matches!(body_layout, BodyLayout::None));
            }
            HeadersParse::Partial => panic!(),
        }
    }

    #[test]
    fn head_request_method_implies_no_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n";
        match parse_headers(raw, Method::Head).unwrap() {
            HeadersParse::Complete { body_layout, .. } => {
                assert!(matches!(body_layout, BodyLayout::None));
            }
            HeadersParse::Partial => panic!(),
        }
    }

    #[test]
    fn connection_close_disables_keep_alive() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        match parse_headers(raw, Method::Get).unwrap() {
            HeadersParse::Complete { keep_alive, .. } => {
                assert!(!keep_alive);
            }
            HeadersParse::Partial => panic!(),
        }
    }
}
