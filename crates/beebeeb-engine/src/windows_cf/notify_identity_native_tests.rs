//! 0.9.3, on real Windows: a trashed item's leftover can sit at the path of a live item, so the delete and rename
//! completions must say which item the entry was. This proves that Windows hands the placeholder's identity to both, for
//! a file, a file made on this PC and converted, and a folder; and that a leftover folder can lose its old identity
//! while it holds something, which is what a new folder over a trashed one needs.

use super::*;
use crate::unknown_check::EntryIdentity;
use crate::watcher::NotifyEvent;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Root {
    key: Option<CF_CONNECTION_KEY>,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for Root {
    fn drop(&mut self) {
        if let Some(revoked) = BRIDGE.revoke() {
            let _ = revoked.drain(Duration::from_secs(3));
        }
        if let Some(key) = self.key.take() {
            // SAFETY: the key of this root's own connection, disconnected once.
            let _ = unsafe { CfDisconnectSyncRoot(key) };
        }
        let _ = unregister_any_sync_root(&self.root);
    }
}

type Events = tokio::sync::mpsc::UnboundedReceiver<NotifyEvent>;

/// The next event `wanted` accepts within 10 s; the others are printed.
fn next(events: &mut Events, wanted: impl Fn(&NotifyEvent) -> bool) -> Option<NotifyEvent> {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        match events.try_recv() {
            Ok(event) if wanted(&event) => return Some(event),
            Ok(event) => println!("notify_identity other event: {event:?}"),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    None
}

fn renamed_as(events: &mut Events, to: &Path) -> Option<String> {
    let event = next(events, |e| matches!(e, NotifyEvent::Rename { target, .. } if target == to));
    let Some(NotifyEvent::Rename { file_id, .. }) = event else {
        panic!("no rename completion")
    };
    file_id
}

fn deleted_as(events: &mut Events, at: &Path) -> Option<String> {
    let event = next(events, |e| matches!(e, NotifyEvent::Delete { path, .. } if path == at));
    let Some(NotifyEvent::Delete { file_id, .. }) = event else {
        panic!("no delete completion")
    };
    file_id
}

/// A delete or rename as Explorer's, by another process: Windows does not report the provider's own to it.
fn elsewhere(verb: &str, paths: &[&Path]) {
    let done = std::process::Command::new("cmd").args(["/d", "/c", verb]).args(paths).output().unwrap();
    assert!(done.status.success(), "{verb}: {}", String::from_utf8_lossy(&done.stderr));
}

/// One test: the callback bridge and the event sender are the process's own.
#[test]
fn delete_and_rename_completions_name_the_item() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    // The long name, as the callbacks give it (a temp folder can come in its 8.3 form).
    let root = root.canonicalize().unwrap();
    let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
    register_test_sync_root(&root).unwrap();
    let mut fixture = Root {
        key: None,
        root: root.clone(),
        _dir: dir,
    };
    let generation = NEXT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    fixture.key = Some(connect_callbacks(&root, generation).unwrap());
    let db = Arc::new(crate::state_db::StateDb::open(fixture._dir.path().join("state.db")).unwrap());
    let api = crate::api_client::ApiClient::new("http://127.0.0.1:9".into(), "token".into(), [7u8; 32]);
    let bridge = EngineBridge::new(&crate::identity::TEST, db, Arc::new(api));
    assert!(BRIDGE.install(generation, Arc::new(bridge)).is_ok(), "the test's bridge answers the callbacks");
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    set_notify_sender(tx);

    // A file from the server.
    placeholders::create_placeholder(&root, "id-file", "a.txt", 5, 1_700_000_000, false).unwrap();
    elsewhere("move", &[&root.join("a.txt"), &root.join("b.txt")]);
    assert_eq!(renamed_as(&mut events, &root.join("b.txt")).as_deref(), Some("id-file"));
    elsewhere("del", &[&root.join("b.txt")]);
    assert_eq!(deleted_as(&mut events, &root.join("b.txt")).as_deref(), Some("id-file"));

    // A file made on this PC, converted when it was queued.
    std::fs::write(root.join("mine.txt"), b"mine").unwrap();
    placeholders::convert_to_unsynced_placeholder(&root.join("mine.txt"), "id-mine").unwrap();
    elsewhere("move", &[&root.join("mine.txt"), &root.join("mine2.txt")]);
    assert_eq!(renamed_as(&mut events, &root.join("mine2.txt")).as_deref(), Some("id-mine"));
    elsewhere("del", &[&root.join("mine2.txt")]);
    assert_eq!(deleted_as(&mut events, &root.join("mine2.txt")).as_deref(), Some("id-mine"));

    // A folder from the server.
    placeholders::create_placeholder(&root, "id-folder", "Docs", 0, 1_700_000_000, true).unwrap();
    elsewhere("move", &[&root.join("Docs"), &root.join("Docs2")]);
    assert_eq!(renamed_as(&mut events, &root.join("Docs2")).as_deref(), Some("id-folder"));
    elsewhere("rmdir", &[&root.join("Docs2")]);
    assert_eq!(deleted_as(&mut events, &root.join("Docs2")).as_deref(), Some("id-folder"));

    // A leftover folder with a leftover file and a new one in it becomes an ordinary folder; its contents stay.
    placeholders::create_placeholder(&root, "id-old", "Reports", 0, 1_700_000_000, true).unwrap();
    let reports = root.join("Reports");
    placeholders::create_placeholder(&reports, "id-old-child", "old.txt", 5, 1_700_000_000, false).unwrap();
    std::fs::write(reports.join("new.txt"), b"new").unwrap();
    assert_eq!(placeholders::entry_identity(&reports), EntryIdentity::Names("id-old".into()));
    registration_teardown::revert(&reports).unwrap();
    assert_eq!(placeholders::entry_identity(&reports), EntryIdentity::NotPlaceholder);
    assert_eq!(
        placeholders::entry_identity(&reports.join("old.txt")),
        EntryIdentity::Names("id-old-child".into())
    );
    assert_eq!(std::fs::read(reports.join("new.txt")).unwrap(), b"new");

    // For the record, not a rule of this test: what a folder made on this PC raises.
    while events.try_recv().is_ok() {}
    std::fs::create_dir(root.join("Plain")).unwrap();
    elsewhere("move", &[&root.join("Plain"), &root.join("Plain2")]);
    elsewhere("rmdir", &[&root.join("Plain2")]);
    std::thread::sleep(Duration::from_secs(2));
    let mut plain = 0;
    while let Ok(event) = events.try_recv() {
        println!("notify_identity plain folder event: {event:?}");
        plain += 1;
    }
    println!("notify_identity plain folder events: {plain}");
}
