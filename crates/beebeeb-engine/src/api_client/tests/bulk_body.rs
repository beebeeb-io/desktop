//! The whole-tree snapshot read (`sync_snapshot`, a bulk GET): a body cut while it streams is read again; a body
//! that arrived whole and is the wrong shape is named, never retried. Shape only, no user data.

use super::*;
use std::io::{Read, Write};

/// Serve one raw response per connection, in order, then stop.
fn serve_each(responses: Vec<String>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for raw in responses {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let mut buf = [0u8; 4096];
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(raw.as_bytes());
        }
    });
    url
}

fn json_200(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Headers promise 200 bytes, 12 arrive, the connection closes: reqwest reports "error decoding response body".
fn cut_body() -> String {
    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 200\r\nconnection: close\r\n\r\n{\"seq_id\":7,".into()
}

const GOOD: &str = r#"{"seq_id":7,"nodes":[{"id":"a"},{"id":"b"}]}"#;

#[test]
fn the_snapshot_shape_decodes() {
    let base = serve_each(vec![json_200(GOOD)]);
    let snap = run_async(link_client(base).sync_snapshot()).unwrap();
    assert_eq!(snap.seq_id, 7);
    assert_eq!(snap.nodes.len(), 2);
}

#[test]
fn a_snapshot_without_nodes_still_decodes_and_extra_fields_are_ignored() {
    let base = serve_each(vec![json_200(r#"{"seq_id":0,"future_field":{"x":1}}"#)]);
    let snap = run_async(link_client(base).sync_snapshot()).unwrap();
    assert_eq!((snap.seq_id, snap.nodes.len()), (0, 0));
}

#[test]
fn one_cut_body_is_read_again_inside_the_request() {
    let base = serve_each(vec![cut_body(), json_200(GOOD)]);
    let snap = run_async(link_client(base).sync_snapshot()).expect("the second read lands");
    assert_eq!(snap.seq_id, 7);
}

#[test]
fn a_body_cut_every_time_is_a_transport_error_after_three_reads() {
    let base = serve_each(vec![cut_body(), cut_body(), cut_body()]);
    let error = run_async(link_client(base).get_typed_bulk::<crate::api_client::SyncSnapshot>("/x")).unwrap_err();
    assert!(matches!(error, DesktopApiError::Transport(_)), "{error}");
}

#[test]
fn a_whole_body_of_the_wrong_shape_is_named_and_not_read_again() {
    // One connection only: a second read would find nobody listening and fail as a transport error instead.
    let base = serve_each(vec![json_200(r#"{"nodes":[]}"#)]);
    let error = run_async(link_client(base).sync_snapshot()).unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("/api/v1/sync/snapshot") && text.contains("seq_id"),
        "{text}"
    );
}
