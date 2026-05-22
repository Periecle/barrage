//! End-to-end smoke test: run the `barrage` binary against a tiny canned
//! HTTP/1.1 server, verify exit code and the JSON output.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn handle_one(stream: &mut TcpStream) -> bool {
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
    let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nOK";
    stream.write_all(resp).is_ok()
}

fn spawn_server() -> (SocketAddr, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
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
            stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
            while handle_one(&mut stream) {}
        }
    });
    (addr, stop)
}

fn binary_path() -> PathBuf {
    // CARGO_BIN_EXE_<name> is set for the binary under test.
    PathBuf::from(env!("CARGO_BIN_EXE_barrage"))
}

#[test]
fn validate_good_yaml_exits_zero() {
    let yaml_path = std::env::temp_dir().join("barrage_validate_ok.yaml");
    std::fs::write(
        &yaml_path,
        r#"
schema_version: 1
name: smoke
target: "http://127.0.0.1:18080"
load:
  warmup_s: 0
  arrival_mode: constant
  workers: 1
  stages:
    - { name: steady, duration: "1s", rps: 1 }
scenarios:
  - { name: g, weight: 1, method: GET, path: "/" }
"#,
    )
    .unwrap();
    let status = Command::new(binary_path())
        .args(["validate"])
        .arg(&yaml_path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0));
}

#[test]
fn validate_bad_yaml_exits_two() {
    let yaml_path = std::env::temp_dir().join("barrage_validate_bad.yaml");
    std::fs::write(&yaml_path, "this: is: not: valid: yaml: nor: schema\n").unwrap();
    let status = Command::new(binary_path())
        .args(["validate"])
        .arg(&yaml_path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

#[test]
fn end_to_end_run_against_canned_server() {
    let (addr, _stop) = spawn_server();
    let yaml_path = std::env::temp_dir().join("barrage_e2e.yaml");
    let json_path = std::env::temp_dir().join("barrage_e2e.json");
    let _ = std::fs::remove_file(&json_path);

    std::fs::write(
        &yaml_path,
        format!(
            r#"
schema_version: 1
name: smoke
target: "http://{addr}"
load:
  warmup_s: 0
  arrival_mode: constant
  workers: 1
  vusers: 8
  stages:
    - {{ name: steady, duration: "2s", rps: 200 }}
scenarios:
  - {{ name: g, weight: 1, method: GET, path: "/", checks: [{{ kind: status, eq: 200 }}] }}
output:
  summary: true
  json: {{ path: "{}", include_histograms: true }}
"#,
            json_path.display()
        ),
    )
    .unwrap();

    let status = Command::new(binary_path())
        .args(["run"])
        .arg(&yaml_path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0), "barrage run did not exit cleanly");

    let json_text = std::fs::read_to_string(&json_path).expect("json output produced");
    let v: serde_json::Value = serde_json::from_str(&json_text).expect("json output is valid");
    assert_eq!(v["schema_version"], "1.0.0");
    let total = v["summary"]["requests_total"].as_u64().unwrap();
    assert!(total >= 50, "expected at least 50 requests, got {total}");
    let errors = v["summary"]["errors_total"].as_u64().unwrap();
    assert_eq!(errors, 0, "expected zero errors against canned server");
    assert!(v["summary"]["latency_us"]["p99"].as_u64().unwrap() > 0);
    assert!(v["histograms"]["overall_latency_us"].is_string());
}
