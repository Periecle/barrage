//! Integration test: barrage HTTP/1.1 client against a small std-thread TCP
//! server that replies with canned HTTP/1.1 responses.
//!
//! Avoids dragging tokio/hyper into this crate's tests.

use barrage_core::Authority;
use barrage_http::{Client, Method, Request};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
enum BodyEncoding {
    ContentLength,
    Chunked,
}

fn handle_one_request(stream: &mut TcpStream, body: &[u8], encoding: BodyEncoding) -> bool {
    // Read until CRLFCRLF.
    let mut accum = Vec::with_capacity(1024);
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return false,
            Ok(n) => {
                accum.extend_from_slice(&buf[..n]);
                if accum.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return false,
        }
    }
    let mut resp = Vec::with_capacity(256 + body.len());
    resp.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
    resp.extend_from_slice(b"Connection: keep-alive\r\n");
    match encoding {
        BodyEncoding::ContentLength => {
            let line = format!("Content-Length: {}\r\n\r\n", body.len());
            resp.extend_from_slice(line.as_bytes());
            resp.extend_from_slice(body);
        }
        BodyEncoding::Chunked => {
            resp.extend_from_slice(b"Transfer-Encoding: chunked\r\n\r\n");
            // Single chunk + terminator.
            let chunk_header = format!("{:x}\r\n", body.len());
            resp.extend_from_slice(chunk_header.as_bytes());
            resp.extend_from_slice(body);
            resp.extend_from_slice(b"\r\n0\r\n\r\n");
        }
    }
    stream.write_all(&resp).is_ok()
}

fn spawn_canned_server(
    body: &'static [u8],
    encoding: BodyEncoding,
) -> (SocketAddr, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(false).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stop_c.load(Ordering::Relaxed) {
                break;
            }
            let Ok(mut stream) = stream else { break };
            stream.set_nodelay(true).ok();
            stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
            // Keep-alive loop on this connection.
            while handle_one_request(&mut stream, body, encoding) {}
        }
    });
    (addr, stop)
}

#[monoio::test_all(timer_enabled = true)]
async fn http1_get_content_length() {
    let (addr, _stop) = spawn_canned_server(b"hello world", BodyEncoding::ContentLength);
    let auth = Authority::parse(&format!("http://{addr}")).unwrap();
    let client = Client::default();
    client.preresolve(&auth).unwrap();

    let req = Request::new(auth.clone(), Method::Get, "/").timeout(Duration::from_secs(2));
    let resp = client.execute(&req).await.unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(&resp.body, b"hello world");
    assert!(resp.keep_alive);
}

#[monoio::test_all(timer_enabled = true)]
async fn http1_get_chunked() {
    let (addr, _stop) = spawn_canned_server(b"chunkydata", BodyEncoding::Chunked);
    let auth = Authority::parse(&format!("http://{addr}")).unwrap();
    let client = Client::default();
    client.preresolve(&auth).unwrap();

    let req = Request::new(auth.clone(), Method::Get, "/").timeout(Duration::from_secs(2));
    let resp = client.execute(&req).await.unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(&resp.body, b"chunkydata");
}

#[monoio::test_all(timer_enabled = true)]
async fn http1_keep_alive_reuses_connection() {
    let (addr, _stop) = spawn_canned_server(b"ok", BodyEncoding::ContentLength);
    let auth = Authority::parse(&format!("http://{addr}")).unwrap();
    let client = Client::default();
    client.preresolve(&auth).unwrap();

    for _ in 0..50_u32 {
        let req = Request::new(auth.clone(), Method::Get, "/").timeout(Duration::from_secs(2));
        let resp = client.execute(&req).await.unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(&resp.body, b"ok");
    }
}

#[monoio::test_all(timer_enabled = true)]
async fn http1_connect_failure_categorized() {
    // Bind a port and immediately drop the listener to free it. There is a
    // small race window where the port could be reused; in practice a fresh
    // ephemeral port is fine for a smoke test.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let auth = Authority::parse(&format!("http://{addr}")).unwrap();
    let client = Client::default();
    client.preresolve(&auth).unwrap();

    let req = Request::new(auth, Method::Get, "/").timeout(Duration::from_millis(200));
    let err = client.execute(&req).await.expect_err("should fail");
    assert_eq!(err.category, barrage_core::ErrorCategory::Connect);
}
