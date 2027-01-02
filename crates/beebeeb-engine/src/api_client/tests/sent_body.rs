//! The body of a piece (`api_client/sent_body.rs`): what is told while it leaves, its length, and a line that stands still.

use super::*;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

const MIB: usize = 1024 * 1024;

/// Keeps what it is told.
#[derive(Default)]
struct Told {
    left: Mutex<Vec<u64>>,
    back: Mutex<Vec<u64>>,
}

impl Told {
    fn sums(&self) -> (u64, u64) {
        (
            self.left.lock().unwrap().iter().sum(),
            self.back.lock().unwrap().iter().sum(),
        )
    }
}

impl Sending for Told {
    fn left(&self, bytes: u64) {
        self.left.lock().unwrap().push(bytes);
    }

    fn back(&self, bytes: u64) {
        self.back.lock().unwrap().push(bytes);
    }
}

/// Reads one request with a body of `length` bytes whole, answers as the server does for a piece, and returns the
/// request's head in lower case.
fn piece_server(length: usize) -> (String, std::thread::JoinHandle<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let mut body = vec![0u8; length];
        stream.read_exact(&mut body).unwrap();
        assert!(body.iter().all(|b| *b == 7), "the bytes of the piece arrive as they are");
        let answer = format!(r#"{{"index":0,"size":{length},"skipped":null}}"#);
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
            answer.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        String::from_utf8_lossy(&head).to_ascii_lowercase()
    });
    (base_url, server)
}

async fn send(base_url: String, length: usize, told: Arc<Told>) -> anyhow::Result<UploadChunkResponse> {
    link_client(base_url)
        .upload_session_chunk_told(
            "session-1",
            0,
            bytes::Bytes::from(vec![7u8; length]),
            SealedFor::ThisAccount,
            Some(told),
        )
        .await
}

#[tokio::test]
async fn what_leaves_is_told_as_it_leaves() {
    let (base_url, server) = piece_server(MIB);
    let told = Arc::new(Told::default());
    let answer = send(base_url, MIB, told.clone()).await.expect("the piece lands");
    server.join().unwrap();
    assert_eq!(answer.size, MIB as i64);
    assert!(told.left.lock().unwrap().len() > 1, "told while it leaves, not once");
    assert_eq!(told.sums(), (MIB as u64, MIB as u64));
}

#[tokio::test]
async fn a_line_that_takes_nothing_ends_long_before_its_time() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (done, until_done) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        // Held open and never read, until the sender is gone.
        let _ = until_done.recv();
        drop(stream);
    });
    let told = Arc::new(Told::default());
    let started = std::time::Instant::now();
    let error = send(base_url, 32 * MIB, told.clone())
        .await
        .expect_err("nobody takes the piece");
    let elapsed = started.elapsed();
    drop(done);
    server.join().unwrap();
    assert!(elapsed < Duration::from_secs(40), "{elapsed:?}");
    assert!(line_stalled(&error), "{error:#}");
    let (left, back) = told.sums();
    assert!(left > 0, "the line took something first");
    assert_eq!(left, back);
}

#[tokio::test]
async fn the_length_is_sent() {
    let (base_url, server) = piece_server(MIB);
    send(base_url, MIB, Arc::new(Told::default()))
        .await
        .expect("the piece lands");
    let head = server.join().unwrap();
    assert!(head.contains("\r\ncontent-length: 1048576\r\n"), "{head}");
    assert!(!head.contains("transfer-encoding"), "{head}");
}
