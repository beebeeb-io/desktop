//! The guard of the data loss of 2026-12-17 (win-04, `board/evidence/drive-complete/win/a-docx/dataloss/` in the
//! workspace): a save made in the app was placed in the sync folder with its last page as zeros, the landing took
//! the place for the save's bytes without reading it, and the watcher sent the broken bytes as the person's edit
//! (version 74). Bytes the engine placed itself, and that are not the save it meant to place, are never a change.

use super::*;

const FILE: &str = "0d0c0000-0000-4000-8000-000000000073";
const SAVED: &[u8] = b"the save made in the app, whole to its very last byte";

/// What the incident left at the path: the save's first bytes, then zeros to the end.
fn broken() -> Vec<u8> {
    let mut bytes = SAVED.to_vec();
    let from = bytes.len() - 11;
    bytes[from..].fill(0);
    bytes
}

/// The engine gave the place at `path` the save `SAVED`: its record, written with the size and write time the file
/// has now (on Windows, under the handle that emptied the placeholder). `landed`: the save's own record is gone.
fn placed(db: &StateDb, path: &Path, landed: bool) {
    let key = syncflow::place_key(path).expect("the file's size and write time");
    let write = crate::state_db::PlaceWrite {
        file_id: FILE.into(),
        write_id: "w73".into(),
        hash: sha256_hex(SAVED),
        payload_path: "staged".into(),
        size_bytes: SAVED.len() as i64,
        modified_at: 1,
    };
    assert_eq!(
        db.record_place_write(&write, key).unwrap(),
        crate::state_db::PlaceRecorded::Bound
    );
    if landed {
        assert!(db.forget_place_write(FILE, "w73").unwrap());
    }
}

/// A write by someone else: other bytes of the same size, and a write time that moved (as every write's does).
fn written_by_the_person(path: &Path, bytes: &[u8]) {
    let before = std::fs::metadata(path).unwrap().modified().unwrap();
    std::fs::write(path, bytes).unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(before + std::time::Duration::from_secs(3))
        .unwrap();
}

#[test]
fn bytes_the_engine_placed_and_that_are_not_the_save_are_never_a_change() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let path = dir.path().join("doc.docx");
    std::fs::write(&path, broken()).unwrap();
    db.upsert_file(&FileEntry {
        file_id: FILE.into(),
        path: "doc.docx".into(),
        status: FileStatus::Local,
        size_bytes: SAVED.len() as i64,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    })
    .unwrap();
    let content = || sync_folder_content(&db, FILE, &path, None).unwrap();
    // Before the save landed: the agreed content is version 72's.
    db.record_local_baseline(FILE, 72, &sha256_hex(b"version seventy-two"))
        .unwrap();
    assert_eq!(
        content(),
        SyncFolderContent::Changed { base: Some(72) },
        "with no record of the placement the broken bytes read as an edit"
    );
    placed(&db, &path, false);
    assert_eq!(content(), SyncFolderContent::OwnPlacement, "before the landing");
    // The landing took the place for the save's bytes (it never read them).
    assert!(db.forget_place_write(FILE, "w73").unwrap());
    db.record_local_baseline(FILE, 73, &sha256_hex(SAVED)).unwrap();
    assert_eq!(
        content(),
        SyncFolderContent::OwnPlacement,
        "after the landing: what 0a4615384 sent as version 74"
    );
    assert!(is_failed_own_placement(&db, FILE, &path).unwrap());

    // Someone else wrote to the file (its write time moved): theirs, a change as always, whatever the record says.
    let edit: Vec<u8> = SAVED.iter().map(|byte| byte.to_ascii_uppercase()).collect();
    written_by_the_person(&path, &edit);
    assert_eq!(content(), SyncFolderContent::Changed { base: Some(73) });
    assert!(!is_failed_own_placement(&db, FILE, &path).unwrap());

    // The save placed whole is the agreed content, with the record or without it.
    std::fs::write(&path, SAVED).unwrap();
    placed(&db, &path, true);
    assert_eq!(content(), SyncFolderContent::Agreed);
    assert!(!is_failed_own_placement(&db, FILE, &path).unwrap());
    // And once the place was read back (the record is gone), other bytes of that size and time are a change again.
    std::fs::write(&path, broken()).unwrap();
    placed(&db, &path, true);
    assert_eq!(content(), SyncFolderContent::OwnPlacement);
    assert!(db.forget_own_placement(FILE, &sha256_hex(SAVED)).unwrap());
    assert_eq!(content(), SyncFolderContent::Changed { base: Some(73) });
}

/// The watcher's whole path: a close of the file with the engine's own broken bytes queues nothing; the same bytes
/// with no record of the placement are queued as an edit, which is what happened on 2026-12-17.
#[tokio::test]
async fn the_watcher_never_sends_the_engines_own_failed_placement() {
    let (_dir, sync_root, server, bridge) = rule3_setup([73u8; 32]);
    seed_uploaded_row(&bridge, &server, FILE);
    let local = sync_root.join("notes.txt");
    std::fs::write(&local, broken()).unwrap();
    bridge.db.record_local_baseline(FILE, 1, &sha256_hex(SAVED)).unwrap();
    placed(&bridge.db, &local, true);
    for source in ["notify", "scan"] {
        assert_eq!(
            crate::watcher::dispatch_local_create_verdict(&bridge, &sync_root, &local, source),
            crate::watcher::ScanDispatch::NotQueued
        );
    }
    assert!(bridge.db.list_operations_for_file(FILE).unwrap().is_empty());
    assert!(bridge.db.forget_own_placement(FILE, &sha256_hex(SAVED)).unwrap());
    assert!(crate::watcher::dispatch_local_create(
        &bridge, &sync_root, &local, "notify"
    ));
    assert_eq!(bridge.db.list_operations_for_file(FILE).unwrap().len(), 1);
}
