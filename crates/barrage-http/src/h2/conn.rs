#![allow(clippy::collapsible_match, clippy::collapsible_if)]
use crate::h1::conn::ConnError;
use crate::h2::flow::FlowControl;
use crate::h2::frame;
use crate::h2::frame::{
    DataFrame, Frame, FrameHeader, HeadersFrame, PingFrame, RstStreamFrame, SettingsFrame,
    WindowUpdateFrame,
};
use crate::h2::hpack_glue::HpackGlue;
use crate::h2::settings::{DEFAULT_INITIAL_WINDOW_SIZE, LocalSettings, ServerSettings};
use crate::request::{Request, Response};
use barrage_core::{BarrageError, ErrorCategory};
use local_sync::mpsc::unbounded;
use local_sync::mpsc::unbounded::Tx as UnboundedSender;
use monoio::io::{AsyncReadRent, AsyncWriteRentExt, Splitable};
use monoio::net::TcpStream;
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFsm {
    Idle,
    Open,
    HalfClosedLocal,
    HalfClosedRemote,
    Closed,
}

#[derive(Debug)]
pub enum StreamEvent {
    Response(Response),
    Data(Vec<u8>, bool),
    Reset(u32),
    Error(ConnError),
}

impl std::fmt::Debug for StreamState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamState").finish_non_exhaustive()
    }
}

pub struct StreamState {
    pub response_tx: UnboundedSender<StreamEvent>,
    pub flow_control: FlowControl,
    pub state: StreamFsm,
    // Collect incoming headers here until END_HEADERS is received
    pub incoming_headers: Vec<u8>,
    pub status: Option<u16>,
    pub parsed_headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct H2Connection {
    // Connection must be cloneable for the pool
    shared: Rc<RefCell<H2Shared>>,
}

pub struct H2Shared {
    keep_alive: bool,
    next_stream_id: u32,
    streams: HashMap<u32, StreamState>,
    conn_flow_control: FlowControl,
    settings: ServerSettings,
    goaway: Option<u32>,
    hpack: HpackGlue,
    frame_writer_tx: UnboundedSender<Frame>,
}

// Ensure it can be debugged properly
impl std::fmt::Debug for H2Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("H2Shared")
            .field("keep_alive", &self.keep_alive)
            .field("next_stream_id", &self.next_stream_id)
            .field("goaway", &self.goaway)
            .finish_non_exhaustive()
    }
}

impl H2Connection {
    pub async fn connect(addr: SocketAddr, timeout: Duration) -> Result<Self, BarrageError> {
        let connect_fut = TcpStream::connect(addr);
        let mut stream = match monoio::time::timeout(timeout, connect_fut).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(BarrageError::Io(e)),
            Err(_) => {
                return Err(BarrageError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "tcp connect timeout",
                )));
            }
        };

        let _ = stream.set_nodelay(true);

        // Send preface
        let (res, _) = stream.write_all(PREFACE.to_vec()).await;
        if let Err(e) = res {
            return Err(BarrageError::Io(e));
        }

        let (frame_writer_tx, mut frame_writer_rx) = unbounded::channel::<Frame>();

        // Create initial settings frame
        let local_settings = LocalSettings::default();
        let settings_frame = Frame::Settings(SettingsFrame {
            ack: false,
            settings: local_settings.to_vec(),
        });

        let (mut read_stream, mut write_stream) = stream.into_split();

        // Spawn writer task
        monoio::spawn(async move {
            while let Some(frame) = frame_writer_rx.recv().await {
                let mut buf = Vec::new();
                frame.write_to(&mut buf);
                if write_stream.write_all(buf).await.0.is_err() {
                    break;
                }
            }
        });

        // Send initial settings
        let _ = frame_writer_tx.send(settings_frame);

        let shared = Rc::new(RefCell::new(H2Shared {
            keep_alive: true,
            next_stream_id: 1,
            streams: HashMap::new(),
            conn_flow_control: FlowControl::new(DEFAULT_INITIAL_WINDOW_SIZE as i32),
            settings: ServerSettings::default(),
            goaway: None,
            hpack: HpackGlue::new(local_settings.header_table_size),
            frame_writer_tx: frame_writer_tx.clone(),
        }));

        // Spawn reader task
        let shared_clone = shared.clone();
        monoio::spawn(async move {
            let mut read_buf = vec![0u8; 8192];
            let mut unprocessed = Vec::new();

            loop {
                let (res, buf) = read_stream.read(read_buf).await;
                read_buf = buf;
                match res {
                    Ok(0) => {
                        // EOF
                        shared_clone.borrow_mut().keep_alive = false;
                        break;
                    }
                    Ok(n) => {
                        unprocessed.extend_from_slice(&read_buf[..n]);

                        while unprocessed.len() >= frame::FRAME_HEADER_LEN {
                            let header =
                                match FrameHeader::parse(&unprocessed[..frame::FRAME_HEADER_LEN]) {
                                    Ok(h) => h,
                                    Err(_) => {
                                        shared_clone.borrow_mut().keep_alive = false;
                                        return;
                                    }
                                };

                            let frame_len = frame::FRAME_HEADER_LEN + header.payload_len as usize;
                            if unprocessed.len() < frame_len {
                                break; // need more data
                            }

                            let payload = &unprocessed[frame::FRAME_HEADER_LEN..frame_len];
                            match Frame::parse(header, payload) {
                                Ok(frame) => {
                                    Self::handle_incoming_frame(shared_clone.clone(), frame);
                                }
                                Err(_) => {
                                    shared_clone.borrow_mut().keep_alive = false;
                                    return; // Protocol error
                                }
                            }

                            unprocessed.drain(..frame_len);
                        }
                    }
                    Err(_) => {
                        shared_clone.borrow_mut().keep_alive = false;
                        break;
                    }
                }
            }
        });

        Ok(Self { shared })
    }

    fn handle_incoming_frame(shared: Rc<RefCell<H2Shared>>, frame: Frame) {
        let mut state = shared.borrow_mut();
        match frame {
            Frame::Settings(s) => {
                if !s.ack {
                    state.settings.apply(&s.settings);
                    let _ = state.frame_writer_tx.send(Frame::Settings(SettingsFrame {
                        ack: true,
                        settings: Vec::new(),
                    }));
                }
            }
            Frame::Ping(p) => {
                if !p.ack {
                    let _ = state.frame_writer_tx.send(Frame::Ping(PingFrame {
                        ack: true,
                        opaque_data: p.opaque_data,
                    }));
                }
            }
            Frame::GoAway(g) => {
                state.goaway = Some(g.last_stream_id);
                state.keep_alive = false;
            }
            Frame::WindowUpdate(w) => {
                if w.stream_id == 0 {
                    let _ = state
                        .conn_flow_control
                        .add_send_window(w.window_size_increment as i32);
                } else if let Some(stream) = state.streams.get_mut(&w.stream_id) {
                    let _ = stream
                        .flow_control
                        .add_send_window(w.window_size_increment as i32);
                }
            }
            Frame::Headers(h) => {
                let stream_id = h.stream_id;
                let end_headers = h.end_headers;
                let end_stream = h.end_stream;

                let hpack_data = if let Some(stream) = state.streams.get_mut(&stream_id) {
                    stream.incoming_headers.extend_from_slice(&h.hpack_data);
                    if end_headers {
                        Some(std::mem::take(&mut stream.incoming_headers))
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(hpack_data) = hpack_data {
                    let decode_res = state.hpack.decode(&hpack_data);
                    if let Some(stream) = state.streams.get_mut(&stream_id) {
                        match decode_res {
                            Ok(headers) => {
                                stream.parsed_headers.extend(headers.clone());

                                for (k, v) in &headers {
                                    if k == ":status" {
                                        if let Ok(status) = v.parse::<u16>() {
                                            stream.status = Some(status);
                                        }
                                    }
                                }

                                if end_stream {
                                    stream.state = StreamFsm::Closed;
                                    let status = stream.status.unwrap_or(200);
                                    let res_headers = std::mem::take(&mut stream.parsed_headers);
                                    let body = std::mem::take(&mut stream.body);

                                    let mut lower = Vec::with_capacity(res_headers.len());
                                    for (k, v) in &res_headers {
                                        if !k.starts_with(':') {
                                            lower.push((k.to_ascii_lowercase(), v.clone()));
                                        }
                                    }

                                    let response = Response {
                                        status,
                                        headers: res_headers
                                            .into_iter()
                                            .filter(|(k, _)| !k.starts_with(':'))
                                            .collect(),
                                        headers_lower: lower,
                                        body,
                                        keep_alive: true, // multiplexed connection
                                    };

                                    let _ =
                                        stream.response_tx.send(StreamEvent::Response(response));
                                }
                            }
                            Err(e) => {
                                let _ = stream.response_tx.send(StreamEvent::Error(e));
                                let _ =
                                    state.frame_writer_tx.send(Frame::RstStream(RstStreamFrame {
                                        stream_id,
                                        error_code: 8, // CANCEL
                                    }));
                            }
                        }
                    }
                }
            }
            Frame::Data(d) => {
                let stream_id = d.stream_id;
                let end_stream = d.end_stream;
                let data_len = d.data.len();

                if let Some(stream) = state.streams.get_mut(&stream_id) {
                    stream.body.extend_from_slice(&d.data);

                    if end_stream {
                        stream.state = StreamFsm::Closed;
                        let status = stream.status.unwrap_or(200);
                        let res_headers = std::mem::take(&mut stream.parsed_headers);
                        let body = std::mem::take(&mut stream.body);

                        let mut lower = Vec::with_capacity(res_headers.len());
                        for (k, v) in &res_headers {
                            if !k.starts_with(':') {
                                lower.push((k.to_ascii_lowercase(), v.clone()));
                            }
                        }

                        let response = Response {
                            status,
                            headers: res_headers
                                .into_iter()
                                .filter(|(k, _)| !k.starts_with(':'))
                                .collect(),
                            headers_lower: lower,
                            body,
                            keep_alive: true,
                        };

                        let _ = stream.response_tx.send(StreamEvent::Response(response));
                    }
                }

                if !end_stream {
                    let len = data_len as i32;
                    let _ = state.conn_flow_control.consume_recv_window(len);
                    if let Some(stream) = state.streams.get_mut(&stream_id) {
                        let _ = stream.flow_control.consume_recv_window(len);
                    }

                    if state.conn_flow_control.recv_window() < crate::h2::flow::WINDOW_LOW {
                        let _ =
                            state
                                .frame_writer_tx
                                .send(Frame::WindowUpdate(WindowUpdateFrame {
                                    stream_id: 0,
                                    window_size_increment: DEFAULT_INITIAL_WINDOW_SIZE,
                                }));
                        let _ = state
                            .conn_flow_control
                            .add_recv_window(DEFAULT_INITIAL_WINDOW_SIZE as i32);
                    }

                    let mut need_update = false;
                    if let Some(stream) = state.streams.get_mut(&stream_id) {
                        if stream.flow_control.recv_window() < crate::h2::flow::WINDOW_LOW {
                            need_update = true;
                            let _ = stream
                                .flow_control
                                .add_recv_window(DEFAULT_INITIAL_WINDOW_SIZE as i32);
                        }
                    }
                    if need_update {
                        let _ =
                            state
                                .frame_writer_tx
                                .send(Frame::WindowUpdate(WindowUpdateFrame {
                                    stream_id,
                                    window_size_increment: DEFAULT_INITIAL_WINDOW_SIZE,
                                }));
                    }
                }
            }
            Frame::RstStream(r) => {
                if let Some(stream) = state.streams.get_mut(&r.stream_id) {
                    stream.state = StreamFsm::Closed;
                    let _ = stream.response_tx.send(StreamEvent::Reset(r.error_code));
                }
            }
            Frame::Continuation(c) => {
                let stream_id = c.stream_id;
                let end_headers = c.end_headers;

                let hpack_data = if let Some(stream) = state.streams.get_mut(&stream_id) {
                    stream.incoming_headers.extend_from_slice(&c.hpack_data);
                    if end_headers {
                        Some(std::mem::take(&mut stream.incoming_headers))
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(hpack_data) = hpack_data {
                    match state.hpack.decode(&hpack_data) {
                        Ok(headers) => {
                            if let Some(stream) = state.streams.get_mut(&stream_id) {
                                stream.parsed_headers.extend(headers.clone());

                                for (k, v) in &headers {
                                    if k == ":status" {
                                        if let Ok(status) = v.parse::<u16>() {
                                            stream.status = Some(status);
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if let Some(stream) = state.streams.get_mut(&stream_id) {
                                let _ = stream.response_tx.send(StreamEvent::Error(e));
                            }
                            let _ = state.frame_writer_tx.send(Frame::RstStream(RstStreamFrame {
                                stream_id,
                                error_code: 8, // CANCEL
                            }));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn keep_alive(&self) -> bool {
        self.shared.borrow().keep_alive
    }

    pub async fn send(&mut self, req: &Request) -> Result<Response, ConnError> {
        let (tx, mut rx) = unbounded::channel::<StreamEvent>();
        let stream_id;

        {
            let mut state = self.shared.borrow_mut();
            if !state.keep_alive || state.goaway.is_some() {
                return Err(ConnError {
                    category: ErrorCategory::Connect,
                    source: BarrageError::Runtime("connection closed".into()),
                });
            }

            stream_id = state.next_stream_id;
            state.next_stream_id += 2;

            state.streams.insert(
                stream_id,
                StreamState {
                    response_tx: tx,
                    flow_control: FlowControl::new(16384),
                    state: StreamFsm::Open,
                    incoming_headers: Vec::new(),
                    status: None,
                    parsed_headers: Vec::new(),
                    body: Vec::new(),
                },
            );

            let mut pseudo_headers = vec![
                (":method".to_string(), req.method.as_str().to_string()),
                (":scheme".to_string(), "http".to_string()), // MVP
                (":authority".to_string(), req.authority.to_string()),
                (":path".to_string(), req.path.clone()),
            ];
            pseudo_headers.extend(req.headers.clone());

            let hpack_data = state.hpack.encode(&pseudo_headers);

            let has_body = req.body.is_some();

            // Send headers frame. Simplification: assuming it fits in one frame (under max_frame_size)
            let _ = state.frame_writer_tx.send(Frame::Headers(HeadersFrame {
                stream_id,
                end_stream: !has_body,
                end_headers: true,
                hpack_data,
            }));

            if let Some(body) = &req.body {
                // Send data frame. Simplification: assuming it fits in one frame and window
                let _ = state.frame_writer_tx.send(Frame::Data(DataFrame {
                    stream_id,
                    end_stream: true,
                    data: body.clone(),
                }));
            }
        }

        // Wait for response
        match rx.recv().await {
            Some(StreamEvent::Response(res)) => Ok(res),
            Some(StreamEvent::Error(e)) => Err(e),
            Some(StreamEvent::Reset(code)) => Err(ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime(format!("stream reset with code {code}")),
            }),
            Some(StreamEvent::Data(..)) => unreachable!(),
            None => Err(ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime("stream channel closed unexpectedly".into()),
            }),
        }
    }
}
