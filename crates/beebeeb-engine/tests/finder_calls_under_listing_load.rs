//! mac-266: Finder creates and the engine's runtime stay quick while 12 clients list a big folder.
//!
//! RC46: twelve Finder listings held all 12 async workers, and everything else waited behind them (uploads, the
//! engine stop, the Finder creates, which the extension then failed after 30 s). Here the REAL socket
//! (`serve_ipc_at_with_ready`) serves a state of ~300,000 rows; 12 client threads list a 4,500-row folder in a loop.
//! Meanwhile, 3 times: (a) a `QueueFinderCreate` of a folder and of a file into the root each answer in <= 1 s and
//! both rows are then in `drive_v2::model::children_of(None)`; (b) a task spawned on the engine's runtime starts
//! within 50 ms. The numbers are printed (`--nocapture`).
//!
//! The 50 ms bound is judged on the BEST of the 3 runs, and is 250 ms when `CI` is set. The RC46 regression holds
//! the runtime for seconds in every run, so the best run still fails; one scheduler hiccup on a loaded 3-core
//! runner (65 ms seen on GitHub macOS, with 12 spinning client threads) does not.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use beebeeb_engine::api_client::ApiClient;
use beebeeb_engine::drive_v2::model::{children_of, Sort};
use beebeeb_engine::engine_bridge::EngineBridge;
use beebeeb_engine::ipc_socket::{serve_ipc_at_with_ready, WriteContentsPolicy};
use beebeeb_engine::state_db::StateDb;

const BIG_FOLDER_ROWS: usize = 4_500;
const OTHER_FOLDERS: usize = 59;
const OTHER_FOLDER_ROWS: usize = 5_008;
const LISTERS: usize = 12;

/// How long a task may wait to start on the engine's runtime, best of the 3 runs.
fn runtime_start_limit() -> Duration {
    if std::env::var_os("CI").is_some() {
        Duration::from_millis(250)
    } else {
        Duration::from_millis(50)
    }
}

fn seed(path: &std::path::Path) -> usize {
    let mut conn = rusqlite::Connection::open(path).unwrap();
    let tx = conn.transaction().unwrap();
    let mut total = 0;
    {
        let mut insert = tx
            .prepare(
                "INSERT INTO files (file_id, path, status, size_bytes, modified_at, remote_updated_at, parent_id, item_kind)
                 VALUES (?1, ?2, 'cloud_only', 1234, 1, 1, ?3, ?4)",
            )
            .unwrap();
        let mut folders: Vec<(String, usize)> = vec![("big".into(), BIG_FOLDER_ROWS)];
        folders.extend((0..OTHER_FOLDERS).map(|i| (format!("other-{i}"), OTHER_FOLDER_ROWS)));
        for (id, rows) in folders {
            insert
                .execute(rusqlite::params![
                    id,
                    format!("/{id}"),
                    Option::<String>::None,
                    "folder"
                ])
                .unwrap();
            total += 1;
            for i in 0..rows {
                insert
                    .execute(rusqlite::params![
                        format!("{id}-{i:05}"),
                        format!("/{id}/file-{i:05}.bin"),
                        id,
                        "file"
                    ])
                    .unwrap();
                total += 1;
            }
        }
    }
    tx.commit().unwrap();
    total
}

fn ask(sock: &std::path::Path, request: &serde_json::Value) -> serde_json::Value {
    let mut stream = UnixStream::connect(sock).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut line = serde_json::to_vec(request).unwrap();
    line.push(b'\n');
    stream.write_all(&line).unwrap();
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).unwrap();
    serde_json::from_str(&reply).unwrap()
}

fn create(
    sock: &std::path::Path,
    name: &str,
    kind: &str,
    contents: Option<&std::path::Path>,
) -> (serde_json::Value, Duration) {
    let started = Instant::now();
    let reply = ask(
        sock,
        &serde_json::json!({ "QueueFinderCreate": {
            "parent_id": null, "filename": name, "kind": kind, "contents_path": contents, "content_type": null
        }}),
    );
    (reply, started.elapsed())
}

#[test]
fn finder_calls_stay_quick_while_twelve_clients_list() {
    let state_dir = tempfile::tempdir().unwrap();
    let sock_dir = tempfile::tempdir().unwrap();
    let sock = sock_dir.path().join("ipc.sock");
    let db_path = state_dir.path().join("state.db");
    let db = Arc::new(StateDb::open(&db_path).unwrap());
    let rows = seed(&db_path);
    println!("seeded {rows} rows, big folder {BIG_FOLDER_ROWS}");

    let api = Arc::new(ApiClient::new("http://127.0.0.1:9".into(), "token".into(), [7u8; 32]));
    let bridge = Arc::new(EngineBridge::new(&beebeeb_engine::identity::TEST, db.clone(), api));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let server = rt.spawn(serve_ipc_at_with_ready(
        sock.clone(),
        db.clone(),
        bridge,
        cancel_rx,
        Some(ready_tx),
        WriteContentsPolicy::AnyPath,
    ));
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .unwrap()
            .unwrap()
    });

    let big = ask(
        &sock,
        &serde_json::json!({ "ListFileProviderItems": { "container_id": "big" } }),
    );
    assert_eq!(
        big["FileProviderItems"]["items"].as_array().unwrap().len(),
        BIG_FOLDER_ROWS
    );

    let stop = Arc::new(AtomicBool::new(false));
    let listings = Arc::new(AtomicUsize::new(0));
    let listers: Vec<_> = (0..LISTERS)
        .map(|_| {
            let (sock, stop, listings) = (sock.clone(), stop.clone(), listings.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let reply = ask(
                        &sock,
                        &serde_json::json!({ "ListFileProviderItems": { "container_id": "big" } }),
                    );
                    assert!(reply.get("FileProviderItems").is_some());
                    listings.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(500));

    let source = sock_dir.path().join("source.txt");
    std::fs::write(&source, b"finder file contents").unwrap();
    let mut failures = Vec::new();
    let mut starts = Vec::new();
    for run in 0..3 {
        let (folder, file) = (format!("load-folder-{run}"), format!("load-file-{run}.txt"));
        let (folder_reply, folder_time) = create(&sock, &folder, "folder", None);
        let (file_reply, file_time) = create(&sock, &file, "file", Some(&source));
        // Ten probes, 10 ms apart: the slowest start is the number.
        let mut started_in = Duration::ZERO;
        for _ in 0..10 {
            let probe = Instant::now();
            let handle = rt.handle().clone();
            let took = rt.block_on(async move { handle.spawn(async move { probe.elapsed() }).await.unwrap() });
            started_in = started_in.max(took);
            std::thread::sleep(Duration::from_millis(10));
        }
        let (items, _) = children_of(&db, None, Sort::default(), 0, usize::MAX).unwrap();
        let both_listed = items.iter().any(|i| i.name == folder) && items.iter().any(|i| i.name == file);
        println!(
            "run {run}: create folder {} ms, create file {} ms, runtime task started after {} ms, both in children_of(None): {both_listed}, listings so far {}",
            folder_time.as_millis(),
            file_time.as_millis(),
            started_in.as_millis(),
            listings.load(Ordering::Relaxed)
        );
        if folder_reply.get("WriteQueued").is_none() || file_reply.get("WriteQueued").is_none() {
            failures.push(format!("run {run}: not queued: {folder_reply} / {file_reply}"));
        }
        if folder_time > Duration::from_secs(1) || file_time > Duration::from_secs(1) {
            failures.push(format!("run {run}: a create took more than 1 s"));
        }
        starts.push(started_in);
        if !both_listed {
            failures.push(format!("run {run}: the creates are not in children_of(None)"));
        }
    }

    let best = starts.iter().min().copied().unwrap();
    if best > runtime_start_limit() {
        failures.push(format!(
            "the runtime was held for {} ms in the best of {} runs (limit {} ms; all runs: {starts:?})",
            best.as_millis(),
            starts.len(),
            runtime_start_limit().as_millis()
        ));
    }

    stop.store(true, Ordering::Relaxed);
    for lister in listers {
        lister.join().unwrap();
    }
    let _ = cancel_tx.send(());
    let _ = rt.block_on(server);
    assert!(failures.is_empty(), "{failures:#?}");
}
