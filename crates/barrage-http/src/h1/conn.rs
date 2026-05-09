//! HTTP/1.1 connection over Monoio's owned-buffer `TcpStream`.

use crate::h1::codec::{
    BodyLayout, ChunkParse, HeadersParse, build_response, parse_chunk_header, parse_headers,
};
use crate::request::{Request, Response};
use barrage_core::BarrageError;
use barrage_core::{ErrorCategory, Result};
use monoio::io::{AsyncReadRent, AsyncWriteRentExt};
use monoio::net::TcpStream;
use std::net::SocketAddr;
use std::time::Duration;

const READ_BUF_SIZE: usize = 8 * 1024;

#[derive(Debug)]
pub struct H1Connection {
    stream: TcpStream,
    keep_alive: bool,
    /// Bytes from a previous response that overlap into the next (rare with
    /// strict server framing, but possible). We never pipeline so this is
    /// usually empty.
    leftover: Vec<u8>,
}

impl H1Connection {
    pub async fn connect(addr: SocketAddr, timeout: Duration) -> Result<Self> {
        let connect_fut = TcpStream::connect(addr);
        let stream = match monoio::time::timeout(timeout, connect_fut).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(BarrageError::Io(e)),
            Err(_) => {
                return Err(BarrageError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "tcp connect timeout",
                )));
            }
        };
        // Disable Nagle for latency on small requests.
        let _ = stream.set_nodelay(true);
        Ok(Self {
            stream,
            keep_alive: true,
            leftover: Vec::new(),
        })
    }

    #[must_use]
    pub fn keep_alive(&self) -> bool {
        self.keep_alive
    }

    /// Send a request and read the full response. On success the connection
    /// remains usable iff `Response::keep_alive` is true.
    pub async fn send(&mut self, req: &Request) -> std::result::Result<Response, ConnError> {
        // Serialize.
        let mut req_buf = Vec::with_capacity(256);
        crate::h1::codec::serialize_request(req, &mut req_buf)
            .map_err(|e| ConnError::with(ErrorCategory::RequestWrite, e))?;

        // Write — owned buffer, returned via BufResult.
        let (write_res, _buf) = self.stream.write_all(req_buf).await;
        write_res.map_err(|e| ConnError::with(ErrorCategory::RequestWrite, BarrageError::Io(e)))?;

        // Read until headers parse.
        let mut accum = std::mem::take(&mut self.leftover);
        let (status, headers, body_layout, keep_alive, body_start) = loop {
            match parse_headers(&accum, req.method) {
                Err(e) => return Err(ConnError::with(ErrorCategory::Protocol, e)),
                Ok(HeadersParse::Complete {
                    status,
                    headers,
                    body_offset,
                    body_layout,
                    keep_alive,
                }) => break (status, headers, body_layout, keep_alive, body_offset),
                Ok(HeadersParse::Partial) => {
                    if !read_more(&mut self.stream, &mut accum).await? {
                        self.keep_alive = false;
                        return Err(ConnError::with(
                            ErrorCategory::ResponseRead,
                            BarrageError::Runtime("eof before response headers".into()),
                        ));
                    }
                }
            }
        };

        // Now read the body per layout.
        let mut body = Vec::new();
        let already = &accum[body_start..];

        match body_layout {
            BodyLayout::None => {
                // Anything after headers belongs to the next response (we don't
                // pipeline, so usually empty).
                if !already.is_empty() {
                    self.leftover.extend_from_slice(already);
                }
            }
            BodyLayout::ContentLength(n) => {
                let needed = usize::try_from(n).unwrap_or(usize::MAX);
                let take_from_already = needed.min(already.len());
                body.extend_from_slice(&already[..take_from_already]);
                let mut remaining = needed - take_from_already;
                if already.len() > take_from_already {
                    self.leftover
                        .extend_from_slice(&already[take_from_already..]);
                }
                while remaining > 0 {
                    let buf = vec_with_capacity(READ_BUF_SIZE.min(remaining));
                    let (res, buf) = self.stream.read(buf).await;
                    let n = match res {
                        Ok(0) => {
                            self.keep_alive = false;
                            return Err(ConnError::with(
                                ErrorCategory::ResponseRead,
                                BarrageError::Runtime("eof in body".into()),
                            ));
                        }
                        Ok(n) => n,
                        Err(e) => {
                            self.keep_alive = false;
                            return Err(ConnError::with(
                                ErrorCategory::ResponseRead,
                                BarrageError::Io(e),
                            ));
                        }
                    };
                    let take = n.min(remaining);
                    body.extend_from_slice(&buf[..take]);
                    if n > take {
                        self.leftover.extend_from_slice(&buf[take..n]);
                    }
                    remaining -= take;
                }
            }
            BodyLayout::Chunked => {
                let mut chunk_accum: Vec<u8> = already.to_vec();
                loop {
                    // Parse one chunk header.
                    let (header_len, size) = loop {
                        match parse_chunk_header(&chunk_accum) {
                            Err(e) => {
                                self.keep_alive = false;
                                return Err(ConnError::with(ErrorCategory::Protocol, e));
                            }
                            Ok(ChunkParse::Complete { header_len, size }) => {
                                break (header_len, size);
                            }
                            Ok(ChunkParse::Partial) => {
                                if !read_more(&mut self.stream, &mut chunk_accum).await? {
                                    self.keep_alive = false;
                                    return Err(ConnError::with(
                                        ErrorCategory::ResponseRead,
                                        BarrageError::Runtime("eof in chunked".into()),
                                    ));
                                }
                            }
                        }
                    };
                    let chunk_data_start = header_len;
                    let chunk_total =
                        chunk_data_start + usize::try_from(size).unwrap_or(usize::MAX) + 2; // +2 for trailing \r\n

                    while chunk_accum.len() < chunk_total {
                        if !read_more(&mut self.stream, &mut chunk_accum).await? {
                            self.keep_alive = false;
                            return Err(ConnError::with(
                                ErrorCategory::ResponseRead,
                                BarrageError::Runtime("eof in chunk body".into()),
                            ));
                        }
                    }

                    if size == 0 {
                        // Trailers (skipped) and final \r\n already counted above.
                        // Discard remainder of the buffer (would be next-response
                        // territory in pipelined mode).
                        if chunk_accum.len() > chunk_total {
                            self.leftover.extend_from_slice(&chunk_accum[chunk_total..]);
                        }
                        break;
                    }
                    body.extend_from_slice(
                        &chunk_accum[chunk_data_start
                            ..chunk_data_start + usize::try_from(size).unwrap_or(0)],
                    );
                    chunk_accum.drain(..chunk_total);
                }
            }
            BodyLayout::UntilClose => {
                body.extend_from_slice(already);
                self.keep_alive = false;
                loop {
                    let buf = vec_with_capacity(READ_BUF_SIZE);
                    let (res, buf) = self.stream.read(buf).await;
                    match res {
                        Ok(0) => break,
                        Ok(n) => body.extend_from_slice(&buf[..n]),
                        Err(e) => {
                            return Err(ConnError::with(
                                ErrorCategory::ResponseRead,
                                BarrageError::Io(e),
                            ));
                        }
                    }
                }
            }
        }

        self.keep_alive = keep_alive;
        Ok(build_response(status, headers, body, keep_alive))
    }
}

async fn read_more(
    stream: &mut TcpStream,
    accum: &mut Vec<u8>,
) -> std::result::Result<bool, ConnError> {
    let buf = vec_with_capacity(READ_BUF_SIZE);
    let (res, buf) = stream.read(buf).await;
    match res {
        Ok(0) => Ok(false),
        Ok(n) => {
            accum.extend_from_slice(&buf[..n]);
            Ok(true)
        }
        Err(e) => Err(ConnError::with(
            ErrorCategory::ResponseRead,
            BarrageError::Io(e),
        )),
    }
}

fn vec_with_capacity(cap: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(cap);
    // SAFETY: We pass this owned buffer to monoio's read; len 0 is correct, the
    // call writes into the spare capacity and returns the new len in the
    // BufResult. Vec::set_len with 0 is a no-op but explicit for clarity.
    v.clear();
    v
}

#[derive(Debug)]
pub struct ConnError {
    pub category: ErrorCategory,
    pub source: BarrageError,
}

impl ConnError {
    fn with(category: ErrorCategory, source: BarrageError) -> Self {
        Self { category, source }
    }
}

impl std::fmt::Display for ConnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.category, self.source)
    }
}

impl std::error::Error for ConnError {}
