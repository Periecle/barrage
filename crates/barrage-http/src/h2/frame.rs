//! HTTP/2 Frame definitions and serialization/deserialization.
//! Based on RFC 7540.

use crate::h1::conn::ConnError;
use barrage_core::{BarrageError, ErrorCategory};

pub const FRAME_HEADER_LEN: usize = 9;

// Frame Types
pub const TYPE_DATA: u8 = 0x0;
pub const TYPE_HEADERS: u8 = 0x1;
pub const TYPE_PRIORITY: u8 = 0x2;
pub const TYPE_RST_STREAM: u8 = 0x3;
pub const TYPE_SETTINGS: u8 = 0x4;
pub const TYPE_PUSH_PROMISE: u8 = 0x5;
pub const TYPE_PING: u8 = 0x6;
pub const TYPE_GOAWAY: u8 = 0x7;
pub const TYPE_WINDOW_UPDATE: u8 = 0x8;
pub const TYPE_CONTINUATION: u8 = 0x9;

// Flags
pub const FLAG_ACK: u8 = 0x1;
pub const FLAG_END_STREAM: u8 = 0x1;
pub const FLAG_END_HEADERS: u8 = 0x4;
pub const FLAG_PADDED: u8 = 0x8;
pub const FLAG_PRIORITY: u8 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub payload_len: u32,
    pub frame_type: u8,
    pub flags: u8,
    pub stream_id: u32,
}

impl FrameHeader {
    pub fn parse(buf: &[u8]) -> Result<Self, ConnError> {
        if buf.len() < FRAME_HEADER_LEN {
            return Err(ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime("incomplete frame header".into()),
            });
        }
        let payload_len = ((buf[0] as u32) << 16) | ((buf[1] as u32) << 8) | (buf[2] as u32);
        let frame_type = buf[3];
        let flags = buf[4];
        let stream_id = u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]) & 0x7FFF_FFFF;

        Ok(Self {
            payload_len,
            frame_type,
            flags,
            stream_id,
        })
    }

    pub fn write_to(&self, buf: &mut Vec<u8>) {
        buf.push((self.payload_len >> 16) as u8);
        buf.push((self.payload_len >> 8) as u8);
        buf.push(self.payload_len as u8);
        buf.push(self.frame_type);
        buf.push(self.flags);
        buf.extend_from_slice(&self.stream_id.to_be_bytes());
    }
}

#[derive(Debug, Clone)]
pub enum Frame {
    Data(DataFrame),
    Headers(HeadersFrame),
    Settings(SettingsFrame),
    Ping(PingFrame),
    GoAway(GoAwayFrame),
    WindowUpdate(WindowUpdateFrame),
    RstStream(RstStreamFrame),
    Continuation(ContinuationFrame),
    Unknown(FrameHeader, Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct DataFrame {
    pub stream_id: u32,
    pub end_stream: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct HeadersFrame {
    pub stream_id: u32,
    pub end_stream: bool,
    pub end_headers: bool,
    pub hpack_data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct SettingsFrame {
    pub ack: bool,
    pub settings: Vec<(u16, u32)>,
}

#[derive(Debug, Clone)]
pub struct PingFrame {
    pub ack: bool,
    pub opaque_data: [u8; 8],
}

#[derive(Debug, Clone)]
pub struct GoAwayFrame {
    pub last_stream_id: u32,
    pub error_code: u32,
}

#[derive(Debug, Clone)]
pub struct WindowUpdateFrame {
    pub stream_id: u32,
    pub window_size_increment: u32,
}

#[derive(Debug, Clone)]
pub struct RstStreamFrame {
    pub stream_id: u32,
    pub error_code: u32,
}

#[derive(Debug, Clone)]
pub struct ContinuationFrame {
    pub stream_id: u32,
    pub end_headers: bool,
    pub hpack_data: Vec<u8>,
}

impl Frame {
    pub fn parse(header: FrameHeader, payload: &[u8]) -> Result<Self, ConnError> {
        if payload.len() != header.payload_len as usize {
            return Err(ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime("payload length mismatch".into()),
            });
        }

        match header.frame_type {
            TYPE_DATA => {
                let end_stream = (header.flags & FLAG_END_STREAM) != 0;
                #[allow(unused_assignments)]
                let mut data_start = 0;
                if (header.flags & FLAG_PADDED) != 0 {
                    if payload.is_empty() {
                        return Err(ConnError {
                            category: ErrorCategory::Protocol,
                            source: BarrageError::Runtime(
                                "padded flag set but payload empty".into(),
                            ),
                        });
                    }
                    let pad_len = payload[0] as usize;
                    data_start = 1;
                    if payload.len() < 1 + pad_len {
                        return Err(ConnError {
                            category: ErrorCategory::Protocol,
                            source: BarrageError::Runtime("padding exceeds payload".into()),
                        });
                    }
                    Ok(Frame::Data(DataFrame {
                        stream_id: header.stream_id,
                        end_stream,
                        data: payload[data_start..payload.len() - pad_len].to_vec(),
                    }))
                } else {
                    Ok(Frame::Data(DataFrame {
                        stream_id: header.stream_id,
                        end_stream,
                        data: payload.to_vec(),
                    }))
                }
            }
            TYPE_HEADERS => {
                let end_stream = (header.flags & FLAG_END_STREAM) != 0;
                let end_headers = (header.flags & FLAG_END_HEADERS) != 0;

                #[allow(unused_assignments)]
                let mut data_start = 0;
                let mut pad_len = 0;
                if (header.flags & FLAG_PADDED) != 0 {
                    if payload.is_empty() {
                        return Err(ConnError {
                            category: ErrorCategory::Protocol,
                            source: BarrageError::Runtime(
                                "padded flag set but payload empty".into(),
                            ),
                        });
                    }
                    pad_len = payload[0] as usize;
                    data_start += 1;
                }

                if (header.flags & FLAG_PRIORITY) != 0 {
                    if payload.len() < data_start + 5 {
                        return Err(ConnError {
                            category: ErrorCategory::Protocol,
                            source: BarrageError::Runtime(
                                "priority flag set but payload too short".into(),
                            ),
                        });
                    }
                    data_start += 5; // skip E, stream dependency, weight
                }

                if payload.len() < data_start + pad_len {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime("padding/priority exceeds payload".into()),
                    });
                }

                Ok(Frame::Headers(HeadersFrame {
                    stream_id: header.stream_id,
                    end_stream,
                    end_headers,
                    hpack_data: payload[data_start..payload.len() - pad_len].to_vec(),
                }))
            }
            TYPE_SETTINGS => {
                let ack = (header.flags & FLAG_ACK) != 0;
                if header.stream_id != 0 {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime("settings frame on non-zero stream".into()),
                    });
                }
                if ack && !payload.is_empty() {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime("settings ack frame with payload".into()),
                    });
                }
                if !payload.len().is_multiple_of(6) {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime(
                            "settings frame payload length not multiple of 6".into(),
                        ),
                    });
                }

                let mut settings = Vec::new();
                for chunk in payload.chunks(6) {
                    let id = u16::from_be_bytes([chunk[0], chunk[1]]);
                    let val = u32::from_be_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]);
                    settings.push((id, val));
                }

                Ok(Frame::Settings(SettingsFrame { ack, settings }))
            }
            TYPE_PING => {
                let ack = (header.flags & FLAG_ACK) != 0;
                if header.stream_id != 0 {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime("ping frame on non-zero stream".into()),
                    });
                }
                if payload.len() != 8 {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime("ping frame payload length not 8".into()),
                    });
                }
                let mut opaque_data = [0u8; 8];
                opaque_data.copy_from_slice(payload);
                Ok(Frame::Ping(PingFrame { ack, opaque_data }))
            }
            TYPE_GOAWAY => {
                if header.stream_id != 0 {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime("goaway frame on non-zero stream".into()),
                    });
                }
                if payload.len() < 8 {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime("goaway frame payload length < 8".into()),
                    });
                }
                let last_stream_id =
                    u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                        & 0x7FFF_FFFF;
                let error_code =
                    u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
                Ok(Frame::GoAway(GoAwayFrame {
                    last_stream_id,
                    error_code,
                }))
            }
            TYPE_WINDOW_UPDATE => {
                if payload.len() != 4 {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime(
                            "window update frame payload length != 4".into(),
                        ),
                    });
                }
                let increment =
                    u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                        & 0x7FFF_FFFF;
                Ok(Frame::WindowUpdate(WindowUpdateFrame {
                    stream_id: header.stream_id,
                    window_size_increment: increment,
                }))
            }
            TYPE_RST_STREAM => {
                if payload.len() != 4 {
                    return Err(ConnError {
                        category: ErrorCategory::Protocol,
                        source: BarrageError::Runtime(
                            "rst stream frame payload length != 4".into(),
                        ),
                    });
                }
                let error_code =
                    u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                Ok(Frame::RstStream(RstStreamFrame {
                    stream_id: header.stream_id,
                    error_code,
                }))
            }
            TYPE_CONTINUATION => {
                let end_headers = (header.flags & FLAG_END_HEADERS) != 0;
                Ok(Frame::Continuation(ContinuationFrame {
                    stream_id: header.stream_id,
                    end_headers,
                    hpack_data: payload.to_vec(),
                }))
            }
            _ => Ok(Frame::Unknown(header, payload.to_vec())),
        }
    }

    pub fn write_to(&self, buf: &mut Vec<u8>) {
        match self {
            Frame::Settings(s) => {
                let header = FrameHeader {
                    payload_len: (s.settings.len() * 6) as u32,
                    frame_type: TYPE_SETTINGS,
                    flags: if s.ack { FLAG_ACK } else { 0 },
                    stream_id: 0,
                };
                header.write_to(buf);
                for (id, val) in &s.settings {
                    buf.extend_from_slice(&id.to_be_bytes());
                    buf.extend_from_slice(&val.to_be_bytes());
                }
            }
            Frame::Headers(h) => {
                let mut flags = 0;
                if h.end_stream {
                    flags |= FLAG_END_STREAM;
                }
                if h.end_headers {
                    flags |= FLAG_END_HEADERS;
                }
                let header = FrameHeader {
                    payload_len: h.hpack_data.len() as u32,
                    frame_type: TYPE_HEADERS,
                    flags,
                    stream_id: h.stream_id,
                };
                header.write_to(buf);
                buf.extend_from_slice(&h.hpack_data);
            }
            Frame::Data(d) => {
                let mut flags = 0;
                if d.end_stream {
                    flags |= FLAG_END_STREAM;
                }
                let header = FrameHeader {
                    payload_len: d.data.len() as u32,
                    frame_type: TYPE_DATA,
                    flags,
                    stream_id: d.stream_id,
                };
                header.write_to(buf);
                buf.extend_from_slice(&d.data);
            }
            Frame::WindowUpdate(w) => {
                let header = FrameHeader {
                    payload_len: 4,
                    frame_type: TYPE_WINDOW_UPDATE,
                    flags: 0,
                    stream_id: w.stream_id,
                };
                header.write_to(buf);
                buf.extend_from_slice(&w.window_size_increment.to_be_bytes());
            }
            Frame::GoAway(g) => {
                let header = FrameHeader {
                    payload_len: 8,
                    frame_type: TYPE_GOAWAY,
                    flags: 0,
                    stream_id: 0,
                };
                header.write_to(buf);
                buf.extend_from_slice(&g.last_stream_id.to_be_bytes());
                buf.extend_from_slice(&g.error_code.to_be_bytes());
            }
            Frame::RstStream(r) => {
                let header = FrameHeader {
                    payload_len: 4,
                    frame_type: TYPE_RST_STREAM,
                    flags: 0,
                    stream_id: r.stream_id,
                };
                header.write_to(buf);
                buf.extend_from_slice(&r.error_code.to_be_bytes());
            }
            Frame::Ping(p) => {
                let header = FrameHeader {
                    payload_len: 8,
                    frame_type: TYPE_PING,
                    flags: if p.ack { FLAG_ACK } else { 0 },
                    stream_id: 0,
                };
                header.write_to(buf);
                buf.extend_from_slice(&p.opaque_data);
            }
            Frame::Continuation(c) => {
                let mut flags = 0;
                if c.end_headers {
                    flags |= FLAG_END_HEADERS;
                }
                let header = FrameHeader {
                    payload_len: c.hpack_data.len() as u32,
                    frame_type: TYPE_CONTINUATION,
                    flags,
                    stream_id: c.stream_id,
                };
                header.write_to(buf);
                buf.extend_from_slice(&c.hpack_data);
            }
            Frame::Unknown(h, payload) => {
                h.write_to(buf);
                buf.extend_from_slice(payload);
            }
        }
    }
}
