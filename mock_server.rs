use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

fn handle_client(mut stream: TcpStream) {
    let mut buf = [0; 1024];
    let response = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {
                if stream.write_all(response).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn main() {
    let listener = Arc::new(TcpListener::bind("127.0.0.1:8080").unwrap());
    println!("Listening on http://127.0.0.1:8080");
    let mut handles = vec![];

    // Spawn 8 acceptor threads
    for _ in 0..8 {
        let listener = Arc::clone(&listener);
        handles.push(thread::spawn(move || {
            for stream in listener.incoming() {
                if let Ok(stream) = stream {
                    let _ = stream.set_nodelay(true);
                    // Spawn a thread per keep-alive connection
                    thread::spawn(|| handle_client(stream));
                }
            }
        }));
    }

    for h in handles {
        let _ = h.join();
    }
}
