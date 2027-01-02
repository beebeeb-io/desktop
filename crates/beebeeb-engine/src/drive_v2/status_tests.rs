//! Tests for the status mappings in `status.rs`: one per field, over plain inputs. Ported from
//! `src-tauri/src/drive_v2/status_tests.rs` (the photo-header tests are in `photo_meta_tests.rs`).

use std::collections::HashMap;
use std::path::PathBuf;

use super::model;
use super::photo_meta::PhotoMeta;
use super::status::*;
use crate::state_db::{FileEntry, FileStatus, ItemKind, UnsentChange};
use crate::transfer_progress::{ActiveTransferDto, Direction};

fn moving(id: &str, direction: Direction, done: u64, total: u64, bps: u64) -> ActiveTransferDto {
    ActiveTransferDto {
        file_id: id.into(),
        name: format!("{id}.jpg"),
        folder: "Trip".into(),
        direction,
        done,
        total,
        buffered: 0,
        speed_bps: bps,
        attention: None,
        action: None,
        failed: false,
        failed_at_secs: None,
    }
}

fn change(id: &str, file_id: Option<&str>, kind: &'static str, group: &str) -> UnsentChange {
    UnsentChange {
        id: id.into(),
        file_id: file_id.map(str::to_string),
        kind,
        path: format!("Trip/{id}.heic"),
        backup: false,
        group: group.into(),
        queued_at: 1_700_000_000,
        retry_at: None,
        parked: false,
        retryable: group == "gave_up",
        blocked: None,
        park: None,
        exits: Vec::new(),
        shared: false,
        new_in_share: false,
        in_trash: false,
        version: None,
    }
}

#[test]
fn backup_view_maps_state_and_last_backup() {
    let marks: HashMap<String, Option<i64>> = [
        ("documents".to_string(), Some(1_700_000_000_000)),
        ("pictures".to_string(), Some(1_700_000_500_000)),
        ("music".to_string(), None),
    ]
    .into();
    assert_eq!(backup_view(&[], &marks, 0).state, BackupState::Off);
    let ready = backup_view(&["music"], &marks, 0);
    assert_eq!(
        (ready.state, ready.last_backup_at, ready.folders_getting_ready),
        (BackupState::GettingReady, None, 1)
    );
    let on = backup_view(&["documents", "pictures", "music"], &marks, 0);
    assert_eq!(on.state, BackupState::On);
    assert_eq!(
        on.last_backup_at.as_deref(),
        Some(model::iso(1_700_000_500).as_str()),
        "the newest pass wins"
    );
    assert_eq!((on.folders_on, on.folders_getting_ready), (3, 1));
    assert_eq!(backup_view(&["documents"], &marks, 1).state, BackupState::Stopped);
}

#[test]
fn upload_rate_counts_uploads_only_and_rounds_time_up() {
    assert_eq!(upload_rate(&[]), (None, None));
    assert_eq!(
        upload_rate(&[moving("a", Direction::Up, 0, 100, 0)]),
        (None, None),
        "no rate measured yet"
    );
    let board = [
        moving("a", Direction::Up, 100, 1_100, 300),
        moving("b", Direction::Down, 0, 9_000, 9_000),
        moving("c", Direction::Up, 0, 1_000, 200),
    ];
    // 1,000 + 1,000 bytes left at 500 B/s.
    assert_eq!(upload_rate(&board), (Some(500), Some(4)));
}

#[test]
fn free_space_takes_the_longest_mount_prefix() {
    let disks = [
        (PathBuf::from("/"), 10),
        (PathBuf::from("/data"), 20),
        (PathBuf::from("/data/usr/other"), 30),
    ];
    assert_eq!(free_space_for(&PathBuf::from("/data/usr/Beebeeb"), &disks), Some(20));
    assert_eq!(free_space_for(&PathBuf::from("/srv"), &disks), Some(10));
    assert_eq!(free_space_for(&PathBuf::from("/srv"), &[]), None);
}

#[test]
fn reasons_are_plain_words_and_only_problems_have_one() {
    assert_eq!(
        reason_for(&change("1", None, "edit", "gave_up")),
        Some("Stopped after 5 tries.")
    );
    let mut blocked = change("2", None, "edit", "waiting");
    blocked.blocked = Some("superseded");
    assert_eq!(reason_for(&blocked), Some("A newer version is already in Beebeeb."));
    assert!(is_problem(&blocked));
    let waiting = change("3", None, "new_file", "waiting");
    assert_eq!(reason_for(&waiting), None);
    assert!(!is_problem(&waiting));
    let other_upload = change("9", None, "edit", "other_upload");
    assert_eq!(
        reason_for(&other_upload),
        Some("Another upload of this file isn’t finished yet. Beebeeb tries again by itself.")
    );
    assert!(!is_problem(&other_upload), "it goes by itself");
    let rows = sync_problems(&[change("1", Some("f1"), "edit", "gave_up"), waiting]);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].name.as_str(), rows[0].folder.as_str(), rows[0].retryable),
        ("1.heic", "Trip", true)
    );
    assert_eq!(rows[0].at.as_deref(), Some(model::iso(1_700_000_000).as_str()));
}

#[test]
fn transfer_rows_merge_board_and_queue_once() {
    let mut failed = moving("f2", Direction::Up, 5, 10, 0);
    failed.failed = true;
    let board = [
        moving("f1", Direction::Up, 2_100_000, 3_600_000, 1),
        moving("s", Direction::Stream, 1, 2, 1),
        failed,
    ];
    let queue = [
        change("op1", Some("f1"), "new_file", "waiting"),
        change("op2", Some("f9"), "new_file", "waiting"),
        change("op3", None, "edit", "gave_up"),
        change("op4", None, "rename", "waiting"),
    ];
    let rows = transfer_rows(&board, &queue);
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        ["f1", "f2", "op2", "op3"],
        "a stream, a duplicate and a waiting rename are left out"
    );
    assert_eq!(
        (rows[0].state, rows[0].bytes, rows[0].total),
        (TransferState::Moving, 2_100_000, Some(3_600_000))
    );
    assert_eq!(rows[1].state, TransferState::Stopped);
    assert_eq!(
        (rows[2].state, rows[2].total, rows[2].folder.as_str()),
        (TransferState::Waiting, None, "Trip")
    );
    assert_eq!(
        (rows[3].state, rows[3].reason, rows[3].retryable),
        (TransferState::Stopped, Some("Stopped after 5 tries."), true)
    );
}

fn entry(id: &str, path: &str, parent: Option<&str>, folder: bool, size: i64) -> FileEntry {
    FileEntry {
        file_id: id.into(),
        path: path.into(),
        status: FileStatus::Local,
        size_bytes: size,
        modified_at: 100,
        content_hash: None,
        remote_updated_at: 100,
        parent_id: parent.map(str::to_string),
        item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
    }
}

#[test]
fn offline_list_has_top_most_kept_items_with_folder_totals() {
    let rows: Vec<(FileEntry, bool, super::dto::DriveItem)> = [
        (entry("d", "Documents", None, true, 0), true),
        (entry("d1", "Documents/a.pdf", Some("d"), false, 1_000), true),
        (entry("d2", "Documents/Sub", Some("d"), true, 0), true),
        (entry("d3", "Documents/Sub/b.pdf", Some("d2"), false, 500), true),
        (entry("x", "Budget.xlsx", None, false, 84), true),
        (entry("y", "Other.txt", None, false, 9), false),
        (entry("dd", "Documents2/c.pdf", None, false, 7), false),
    ]
    .into_iter()
    .map(|(e, k)| {
        let item = model::item_from(&e, None, None);
        (e, k, item)
    })
    .collect();
    let list = offline_entries(&rows);
    let got: Vec<(&str, Option<u64>, i64)> = list.iter().map(|o| (o.item.id.as_str(), o.items, o.bytes)).collect();
    assert_eq!(got, [("d", Some(2), 1_500), ("x", None, 84)]);
}

/// Each entry with whether it is kept, as `offline_entries` takes them: the id, items and bytes of every row it lists.
fn offline_totals(rows: Vec<(FileEntry, bool)>) -> Vec<(String, Option<u64>, i64)> {
    let rows: Vec<(FileEntry, bool, super::dto::DriveItem)> = rows
        .into_iter()
        .map(|(e, k)| {
            let item = model::item_from(&e, None, None);
            (e, k, item)
        })
        .collect();
    offline_entries(&rows)
        .into_iter()
        .map(|o| (o.item.id, o.items, o.bytes))
        .collect()
}

#[test]
fn offline_list_counts_a_file_in_every_listed_folder_above_it() {
    // "Inner" is kept, the folder it is in is not, and the one above that is: both kept ones are listed.
    let got = offline_totals(vec![
        (entry("o", "Outer", None, true, 0), true),
        (entry("o1", "Outer/a.pdf", Some("o"), false, 1_000), true),
        (entry("m", "Outer/Middle", Some("o"), true, 0), false),
        (entry("m1", "Outer/Middle/b.pdf", Some("m"), false, 200), false),
        (entry("i", "Outer/Middle/Inner", Some("m"), true, 0), true),
        (entry("i1", "/Outer/Middle/Inner/c.pdf", Some("i"), false, 30), true),
    ]);
    assert_eq!(
        got,
        [("i".to_string(), Some(1), 30), ("o".to_string(), Some(3), 1_230)]
    );
}

#[test]
fn offline_list_gives_two_kept_folders_with_one_path_the_same_totals() {
    let got = offline_totals(vec![
        (entry("own", "Trip", None, true, 0), true),
        (entry("shared", "Trip", None, true, 0), true),
        (entry("t1", "Trip/a.jpg", Some("own"), false, 40), true),
        (entry("t2", "Trip/b.jpg", Some("shared"), false, 2), true),
    ]);
    assert_eq!(
        got,
        [("own".to_string(), Some(2), 42), ("shared".to_string(), Some(2), 42)]
    );
}

#[test]
fn drive_status_serialises_unknowns_as_absent_and_no_secret_field() {
    let value = serde_json::to_value(DriveStatus::default()).unwrap();
    for absent in [
        "metered",
        "uploadBps",
        "etaSeconds",
        "fileCount",
        "freeSpaceBytes",
        "listing",
    ] {
        assert!(value.get(absent).is_none(), "{absent} must be absent when unknown");
    }
    assert_eq!(value["backup"]["state"], "off");
    super::model_tests::assert_no_secret_fields(&value, "DriveStatus");
    let rows = transfer_rows(
        &[moving("f1", Direction::Up, 1, 2, 1)],
        &[change("op", None, "edit", "gave_up")],
    );
    super::model_tests::assert_no_secret_fields(&serde_json::to_value(&rows).unwrap(), "TransferRow");
    super::model_tests::assert_no_secret_fields(
        &serde_json::to_value(sync_problems(&[change("op", None, "edit", "gave_up")])).unwrap(),
        "SyncProblem",
    );
    super::model_tests::assert_no_secret_fields(
        &serde_json::to_value(PhotoMeta {
            uploading: true,
            ..PhotoMeta::default()
        })
        .unwrap(),
        "PhotoMeta",
    );
}

/// Not in the Tauri file: what `is_problem` counts (a stop, a block, a park, an upload not marked synced) and what it
/// leaves out (a change that only waits, or waits for its folder).
#[test]
fn a_problem_is_a_stop_a_block_a_park_or_an_unmarked_upload() {
    assert!(is_problem(&change("1", None, "edit", "gave_up")));
    assert!(is_problem(&change("2", None, "new_file", "not_marked_synced")));
    let mut parked = change("3", None, "edit", "waiting");
    parked.parked = true;
    assert!(is_problem(&parked));
    let mut blocked = change("4", None, "edit", "waiting");
    blocked.blocked = Some("superseded");
    assert!(is_problem(&blocked));
    assert!(!is_problem(&change("5", None, "edit", "waiting")));
    assert!(!is_problem(&change("6", None, "new_file", "waiting_for_folder")));
}

/// A Mac: a new file there was no room for that is in the Trash says how it is sent, and is no problem.
#[cfg(target_os = "macos")]
#[test]
fn a_refused_new_file_in_the_trash_says_how_it_is_sent_and_is_no_problem() {
    for group in ["quota", "account_refused"] {
        let mut refused = change("1", Some("f1"), "new_file", group);
        assert!(is_problem(&refused), "{group}: not in the Trash");
        refused.in_trash = true;
        assert_eq!(
            reason_for(&refused),
            Some("In the Trash, and only on this Mac. Put it back to send it."),
            "{group}"
        );
        assert!(!is_problem(&refused), "{group}");
    }
}

#[test]
fn file_with_queued_upload_is_waiting_never_synced() {
    let e = entry("n", "new.txt", None, false, 5);
    let item = model::item_from(&e, None, None);
    assert_eq!(item.local, Some(super::dto::LocalState::Downloaded));
    assert_eq!(
        model::with_queue(item.local.clone(), true),
        Some(super::dto::LocalState::Syncing)
    );
    assert_eq!(
        model::with_queue(item.local, false),
        Some(super::dto::LocalState::Downloaded)
    );
}

/// A Mac: a kept file reads as kept from the press on and says whether its bytes are here; a kept folder is available
/// offline once all of it is. Off a Mac the words are what they were.
#[test]
fn on_a_mac_a_kept_row_says_whether_its_bytes_are_here() {
    use super::dto::LocalState;
    use super::model::{item_for_entry, local_state};
    use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};
    assert_eq!(local_state(&FileStatus::CloudOnly, false, true), Some(LocalState::OnlineOnly));
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let put = |id: &str, path: &str, folder: bool| {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 10,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
        };
        db.upsert_file_with_contract(&entry, |contract| contract.item_kind = entry.item_kind.clone())
            .unwrap();
    };
    put("d", "D", true);
    put("f", "D/f.txt", false);
    db.set_recursive_pin("d", true, 1).unwrap();
    let mark = |id: &str| item_for_entry(&db, &db.get_file(id).unwrap().unwrap()).unwrap().local;
    crate::file_provider_port::with_finder_copies(Default::default(), || {
        assert_eq!((mark("d"), mark("f")), (Some(LocalState::Keeping), Some(LocalState::Keeping)));
        db.set_status("f", FileStatus::Local).unwrap();
        assert_eq!(mark("d"), Some(LocalState::AvailableOffline));
        assert_eq!(mark("f"), Some(LocalState::AvailableOffline));
        // Being changed here: its bytes are here, so it stays available offline.
        db.set_status("f", FileStatus::Uploading).unwrap();
        assert_eq!(mark("f"), Some(LocalState::AvailableOffline));
    });
}

/// A Mac: Finder's own answer decides a kept folder's mark, over the engine's record of its files, both ways.
#[test]
fn on_a_mac_a_kept_folder_is_available_offline_only_when_finder_holds_its_files() {
    use super::dto::LocalState;
    use super::model::item_for_entry;
    use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    for (id, path, kind) in [
        ("d", "D", ItemKind::Folder),
        ("a", "D/a.txt", ItemKind::File),
        ("b", "D/sub/b.txt", ItemKind::File),
        ("free", "free.txt", ItemKind::File),
    ] {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::Local,
            size_bytes: 10,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: kind,
        };
        db.upsert_file_with_contract(&entry, |contract| contract.item_kind = entry.item_kind.clone())
            .unwrap();
    }
    db.set_recursive_pin("d", true, 1).unwrap();
    let mark = || item_for_entry(&db, &db.get_file("d").unwrap().unwrap()).unwrap().local;
    let port = std::sync::Arc::new(crate::file_provider_port::FinderCopiesPort::default());
    crate::file_provider_port::with_finder_copies(port.clone(), || {
        port.holds_only(&["a"]);
        assert_eq!(mark(), Some(LocalState::Keeping), "Finder let one go, whatever the engine records");
        port.holds_only(&["a", "b"]);
        assert_eq!(mark(), Some(LocalState::AvailableOffline));
        db.set_status("a", FileStatus::CloudOnly).unwrap();
        assert_eq!(mark(), Some(LocalState::AvailableOffline), "the engine lost its record, Finder holds it");
    });
}
