//! The index in `state.db` (`names`) against the one in memory it replaced: the same answers in the same order, the same
//! hidden rows, after every kind of change; and the names go when the file or the account goes.

use std::collections::BTreeSet;

use rusqlite::Connection;

use super::names;
use super::push_tests::{apply, open_db, records, reference_names};
use super::*;
use crate::owner_keys::OwnedKeyRecord;
use crate::state_db::{FileEntry, FileStatus, ItemKind, Namespace, OperationKind, PendingOperation, StateDb};

fn library() -> Vec<(String, String)> {
    let mut names = reference_names(600);
    let odd = [
        "myVacationPhoto IMG_2024.JPG",
        "MyVacationphoto img 2024.jpg",
        "Café_Münchën.txt",
        "cafe munchen.txt",
        "song song.SONG",
        "ΟΔΟΣ.ΟΔΟΣ",
        "su\u{FB00}ix ①.txt",
        "...",
        "İstanbul Straße.pdf",
        " report ",
        "report",
        "Report",
        "report-report 000012",
        "日本語 ファイル.txt",
        "a_b_a.txt",
        "aab ab.txt",
        // Beside the hundred names that start with it: the whole query, whatever is around it, is still found.
        "scan",
        " SCAN",
        "Scan ",
        "\u{3000}scan",
        "scán",
        "scan!",
        "scan\u{E9}",
        "SCAN 0.pdf",
        "myScan.txt",
    ];
    names.extend(
        odd.iter()
            .enumerate()
            .map(|(i, name)| (format!("odd-{i:02}"), (*name).to_string())),
    );
    // The same name in many folders: only the path says which comes first.
    names.extend((0..30).map(|i| (format!("same-{:02}", 29 - i), "index.ts".to_string())));
    names
}

const QUERIES: [&str; 38] = [
    "scan",
    "sca",
    "scan!",
    "one two three four five six seven eight scan",
    "report",
    "Report",
    " report ",
    "annual report",
    "report annual",
    "rep",
    "ort",
    "e",
    "0000",
    "000012",
    "pdf",
    ".pdf",
    "café",
    "cafe",
    "munchen",
    "vacation photo",
    "vacationphoto",
    "photo",
    "my",
    "song",
    "οδος",
    "ΟΔΟΣ",
    "suffix",
    "istanbul",
    "strasse",
    "straße",
    "ファイル",
    "ab",
    "a b",
    "index.ts",
    "index",
    "...",
    "-",
    "no such name",
];

/// Every query, with and without shared rows, cut short and not: the old code's answer. Also the numbers of the buckets.
fn assert_as_in_memory(db: &StateDb, after: &str) {
    let old = build_local_index(db).unwrap();
    for query in QUERIES {
        for exclude_shared in [false, true] {
            for limit in [0, 1, 7, 50, 5_000] {
                let got = search_local(db, query, limit, exclude_shared).unwrap();
                let want = query_local_index(&old, query, limit, exclude_shared);
                assert!(
                    got == want,
                    "{after}: {query:?} limit {limit} exclude_shared {exclude_shared}: {:?} instead of {:?}",
                    got.results.iter().map(|r| &r.file_id).collect::<Vec<_>>(),
                    want.results.iter().map(|r| &r.file_id).collect::<Vec<_>>()
                );
            }
        }
    }
    assert!(
        names::digests(db).unwrap() == BucketDigests::scan(&old),
        "{after}: the numbers"
    );
}

fn change_contract(db: &StateDb, id: &str, change: impl FnOnce(&mut crate::state_db::FileContractState)) {
    let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
    change(&mut contract);
    db.set_file_contract_state(&contract).unwrap();
}

#[test]
fn quick_search_answers_what_the_index_in_memory_answers_after_every_change() {
    let (dir, db) = open_db();
    let mut index = IncrementalLocalIndex::new();
    let mut names = library();
    let placed = |names: &[(String, String)]| {
        let mut rows = records(names);
        for (i, row) in rows.values_mut().enumerate() {
            row.rel_path = format!("Folder {}/{}", (i * 7) % 13, row.name);
        }
        rows
    };
    assert_eq!(apply(&mut index, &db, placed(&names)), names.len());
    assert_as_in_memory(&db, "first");

    names.remove(100);
    names[5].1 = "Renamed myReport 5.pdf".into();
    names[6].1 = names[6].1.to_uppercase();
    names.push(("added".into(), "an added report.txt".into()));
    apply(&mut index, &db, placed(&names));
    assert_as_in_memory(&db, "renamed, removed, added");

    for id in ["odd-09", "odd-10", "same-03"] {
        change_contract(&db, id, |contract| contract.namespace = Namespace::SharedWithMe);
    }
    assert_as_in_memory(&db, "shared with me");
    change_contract(&db, "odd-11", |contract| contract.item_kind = ItemKind::Folder);
    assert_as_in_memory(&db, "a folder");

    let mut record = OwnedKeyRecord {
        file_id: "odd-12".into(),
        ..Default::default()
    };
    record.blocked_fingerprint = Some(record.fingerprint());
    db.put_owned_key_record(&record).unwrap();
    assert_as_in_memory(&db, "a blocked key");
    assert!(
        !search_local(&db, "000012", 50, false)
            .unwrap()
            .results
            .iter()
            .any(|r| r.file_id == "odd-12")
    );
    record.blocked_fingerprint = None;
    db.put_owned_key_record(&record).unwrap();
    assert_as_in_memory(&db, "the key opens again");
    assert!(
        search_local(&db, "000012", 50, false)
            .unwrap()
            .results
            .iter()
            .any(|r| r.file_id == "odd-12")
    );

    // A device's manifest is hidden from the moment the server says which folder is the Backups root, and no longer.
    let mut rows = placed(&names);
    let manifest = beebeeb_core::backup::MANIFEST_NAME;
    for (id, path) in [
        ("root", "Backups".to_string()),
        ("manifest", format!("Backups/OtherPC/{manifest}")),
    ] {
        let mut row = rows["added"].clone();
        (row.file_id, row.rel_path) = (id.into(), path);
        rows.insert(id.into(), row);
    }
    apply(&mut index, &db, rows);
    change_contract(&db, "root", |contract| contract.item_kind = ItemKind::Folder);
    let offered = |db: &StateDb| {
        search_local(db, "device", 50, false)
            .unwrap()
            .results
            .iter()
            .any(|r| r.file_id == "manifest")
    };
    assert!(offered(&db), "setup: an ordinary folder called Backups hides nothing");
    db.set_system_role("root", Some(beebeeb_types::backup::SystemRole::BackupsRoot))
        .unwrap();
    assert!(!offered(&db));
    assert_as_in_memory(&db, "a backups root");
    db.set_system_role("root", None).unwrap();
    assert!(offered(&db));

    // Another connection's writes and a new id are seen too.
    Connection::open(dir.path().join("state.db"))
        .unwrap()
        .execute_batch(
            "UPDATE files SET path = 'Elsewhere/written report.txt' WHERE file_id = 'odd-01';
             UPDATE files SET file_id = 'landed' WHERE file_id = 'odd-02';
             DELETE FROM files WHERE file_id = 'odd-03';",
        )
        .unwrap();
    assert_as_in_memory(&db, "written by another connection");
    assert!(index.refresh(&db).unwrap() == 0, "the searches read every change");
    let before = index.generation();
    index.refresh(&db).unwrap();
    assert_eq!(index.generation(), before, "nothing changed since");
}

/// A folder that is renamed, renamed back, trashed, restored and deleted, and a row the server moved: the writers that
/// touch many rows in one statement are seen as the others are.
#[test]
fn the_index_follows_moves_trash_and_deletes_of_a_folder() {
    let (_dir, db) = open_db();
    let mut index = IncrementalLocalIndex::new();
    let names: Vec<_> = (0..20)
        .map(|i| (format!("in-{i:02}"), format!("report {i}.pdf")))
        .chain([
            ("folder".to_string(), "Work".to_string()),
            ("moved".to_string(), "scan.pdf".to_string()),
        ])
        .collect();
    let mut rows = records(&names);
    for (id, row) in rows.iter_mut() {
        row.rel_path = if id.starts_with("in-") {
            format!("Work/{}", row.name)
        } else {
            row.name.clone()
        };
    }
    apply(&mut index, &db, rows);
    change_contract(&db, "folder", |contract| contract.item_kind = ItemKind::Folder);
    for i in 0..20 {
        change_contract(&db, &format!("in-{i:02}"), |contract| {
            contract.parent_id = Some("folder".into())
        });
    }
    assert_as_in_memory(&db, "a folder with files");

    let op = PendingOperation {
        op_id: "rename".into(),
        kind: OperationKind::RenameFile,
        file_id: Some("folder".into()),
        parent_id: None,
        target_path: Some("Projects".into()),
        metadata_json: Some(r#"{"local_rename":true,"vacated_path":"Work"}"#.into()),
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 25,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 0,
        updated_at: 0,
    };
    let place = |db: &StateDb| {
        search_local(db, "report 7", 1, false).unwrap().results[0]
            .rel_path
            .clone()
    };
    db.enqueue_app_rename(&op, "folder", "Work", "Projects", None).unwrap();
    assert_eq!(place(&db), "Projects/report 7.pdf");
    assert_as_in_memory(&db, "the folder was renamed");
    assert!(db.revert_app_rename(&op).unwrap());
    assert_eq!(place(&db), "Work/report 7.pdf");
    assert_as_in_memory(&db, "the rename was taken back");

    db.set_status("moved", FileStatus::Uploading).unwrap();
    db.follow_server_place("moved", Some("letter.pdf"), Some("folder"), "Work")
        .unwrap();
    let found = search_local(&db, "letter", 5, false).unwrap().results;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].rel_path, "Work/letter.pdf");
    assert!(
        search_local(&db, "scan", 5, false).unwrap().results.is_empty(),
        "not by its old name"
    );
    assert_as_in_memory(&db, "the server moved a file");

    db.mark_subtree_trashing("folder").unwrap();
    assert_as_in_memory(&db, "in the Trash");
    db.untrash_restored("folder").unwrap();
    assert_as_in_memory(&db, "out of the Trash");

    assert!(!db.delete_file_subtree("folder").unwrap().is_empty());
    assert_eq!(
        db.search_name_count().unwrap(),
        0,
        "the names went with the rows, before any refresh"
    );
    assert_as_in_memory(&db, "deleted");
}

/// How many rows each of the index's tables has.
fn rows(dir: &tempfile::TempDir) -> [i64; 4] {
    let conn = Connection::open(dir.path().join("state.db")).unwrap();
    ["search_names", "search_dirty", "search_buckets", "search_hidden"].map(|table| {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
            .unwrap()
    })
}

/// A name leaves with its file, in the same transaction, and every one with the account.
#[test]
fn the_names_go_with_the_file_and_with_the_account() {
    for sign_out in [
        (|db: &StateDb| db.clear_account_data(false).unwrap()) as fn(&StateDb),
        |db| db.finish_windows_signout().unwrap(),
    ] {
        let (dir, db) = open_db();
        let mut index = IncrementalLocalIndex::new();
        apply(&mut index, &db, records(&reference_names(50)));
        assert_eq!(rows(&dir)[0], 50);
        db.delete_file(&reference_names(1)[0].0).unwrap();
        assert_eq!(rows(&dir)[0], 49, "before any refresh");
        sign_out(&db);
        assert_eq!(rows(&dir), [0, 0, 0, 0]);
        assert!(!db.has_account_data().unwrap());

        // The next account finds nothing of it, and its own names are indexed.
        assert_eq!(index.refresh(&db).unwrap(), 0);
        assert!(search_local(&db, "report", 50, false).unwrap().results.is_empty());
        apply(
            &mut index,
            &db,
            records(&[("theirs".into(), "their report.txt".into())]),
        );
        assert_eq!(search_local(&db, "report", 50, false).unwrap().results.len(), 1);
    }
}

/// A database from before the tables, and one whose names were made by a core that tokenizes another way: every row is
/// read once, and after that only what changed.
#[test]
fn an_older_database_and_an_older_format_are_read_once_whole() {
    let (dir, db) = open_db();
    let mut index = IncrementalLocalIndex::new();
    let names = library();
    apply(&mut index, &db, records(&names));
    drop(db);
    let path = dir.path().join("state.db");
    let conn = Connection::open(&path).unwrap();
    let triggers: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND instr(sql, 'search_dirty') > 0")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(triggers.len(), 9);
    for trigger in triggers {
        conn.execute_batch(&format!("DROP TRIGGER {trigger}")).unwrap();
    }
    conn.execute_batch(
        "DROP TABLE search_names; DROP TABLE search_dirty; DROP TABLE search_buckets; DROP TABLE search_hidden;
         DROP INDEX idx_owned_keys_blocked;",
    )
    .unwrap();
    drop(conn);

    let db = StateDb::open(&path).unwrap();
    let mut index = IncrementalLocalIndex::new();
    assert_eq!(index.refresh(&db).unwrap(), names.len());
    assert_as_in_memory(&db, "an older database");

    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "UPDATE search_names SET normalized = 'as another core said' WHERE file_id < 'b0000004-0025-4000-8000-000000000020';
             UPDATE search_buckets SET digest = zeroblob(16) WHERE bucket >= 0;
             UPDATE search_buckets SET digest = x'01' WHERE bucket = -1;",
        )
        .unwrap();
    assert_eq!(index.refresh(&db).unwrap(), 32);
    assert_as_in_memory(&db, "an older format");
    assert_eq!(index.refresh(&db).unwrap(), 0);
}

/// The one name in a bucket's rows that is not in the bucket is not handed to core: a bucket's index holds its files
/// whole and only the bucket's own words of any other.
#[test]
fn a_bucket_is_read_without_the_names_of_the_files_that_only_share_a_word() {
    let (_dir, db) = open_db();
    let mut index = IncrementalLocalIndex::new();
    let names = reference_names(500);
    apply(&mut index, &db, records(&names));
    let buckets = names::bucketing();
    let bucket = buckets.shard_for_token("annual");
    let mut one = names::bucketing();
    names::read_buckets(&db, &[(bucket, None)]).unwrap()[0].put_in(&mut one);
    let home: BTreeSet<String> = names
        .iter()
        .filter(|(id, _)| buckets.shard_for_file(id) == bucket)
        .map(|(id, _)| id.clone())
        .collect();
    let whole = one.query("pdf");
    assert!(!home.is_empty() && whole.is_subset(&home) || buckets.shard_for_token("pdf") == bucket);
    assert!(
        one.query("annual").len() > home.len(),
        "the word itself, of every file that has it"
    );
}

/// The index is not started on a disk that is nearly full; a system that does not say how full it is stops nothing.
#[test]
fn the_index_is_only_built_with_room_on_the_disk() {
    assert!(names::room_to_build(None).is_ok());
    assert!(names::room_to_build(Some(1 << 30)).is_ok());
    assert!(matches!(
        names::room_to_build(Some(25 << 20)),
        Err(names::PutOff::NoRoom)
    ));
}

/// Files with these names, no refresh of the index.
fn add(db: &StateDb, names: &[(String, String)]) {
    for (id, name) in names {
        db.upsert_file(&FileEntry {
            file_id: id.clone(),
            path: name.clone(),
            status: FileStatus::Local,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
    }
}

/// A build that failed is not begun again at once, by the engine or by a window; later it is.
#[test]
fn a_build_that_failed_waits_before_the_next() {
    let (dir, db) = open_db();
    let names = reference_names(50);
    add(&db, &names);
    let other = Connection::open(dir.path().join("state.db")).unwrap();
    other
        .execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON search_names BEGIN SELECT RAISE(ABORT, 'full'); END;")
        .unwrap();
    let put_off = |error: anyhow::Error| error.is::<names::PutOff>();
    let mut index = IncrementalLocalIndex::new();
    assert!(!put_off(index.refresh(&db).unwrap_err()), "the failure itself");
    assert!(put_off(names::refresh(&db, &|| false).unwrap_err()));
    assert_eq!(index.refresh(&db).unwrap(), 0, "the engine's round goes on without it");
    assert_eq!(index.file_count(), None);
    let window = |pressed: bool| names::refresh_search_index_unless_busy(&db, pressed, &|| false);
    assert!(put_off(window(false).unwrap_err()));
    assert!(!put_off(window(true).unwrap_err()), "a press tries at once");
    other.execute_batch("DROP TRIGGER refuse;").unwrap();
    assert!(put_off(window(false).unwrap_err()), "and that one failed too");
    assert!(!search_index_built(&db));

    // As if the wait is over.
    names::refresh_turn(&db).lock().unwrap().failed = None;
    assert_eq!(index.refresh(&db).unwrap(), names.len());
    assert!(search_index_built(&db));
}

/// The next account's index does not wait for a build of the last one that failed.
#[test]
fn a_build_that_failed_for_one_account_does_not_hold_up_the_next() {
    let (dir, db) = open_db();
    let of = |id: &str| crate::account_binding::Identity::new(Some(id), None);
    db.set_owner(&of("first")).unwrap();
    add(&db, &reference_names(5));
    let other = Connection::open(dir.path().join("state.db")).unwrap();
    other
        .execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON search_names BEGIN SELECT RAISE(ABORT, 'no'); END;")
        .unwrap();
    names::refresh(&db, &|| false).unwrap_err();
    other.execute_batch("DROP TRIGGER refuse;").unwrap();
    assert!(names::refresh(&db, &|| false).unwrap_err().is::<names::PutOff>());
    db.set_owner(&of("second")).unwrap();
    assert_eq!(names::refresh(&db, &|| false).unwrap(), 5);
}

/// A disk with this much free, for this thread, until it is dropped.
struct Free;

impl Free {
    fn of(bytes: u64) -> Self {
        names::FREE.set(Some(bytes));
        Free
    }
}

impl Drop for Free {
    fn drop(&mut self) {
        names::FREE.set(None);
    }
}

fn waiting(dir: &tempfile::TempDir) -> Vec<String> {
    let conn = Connection::open(dir.path().join("state.db")).unwrap();
    let mut stmt = conn.prepare("SELECT file_id FROM search_dirty ORDER BY seq").unwrap();
    let ids = stmt.query_map([], |row| row.get(0)).unwrap();
    ids.collect::<rusqlite::Result<_>>().unwrap()
}

/// On a disk that is too full the list of changes that wait does not grow, a window is told why, and with room the next
/// refresh reads every file.
#[test]
fn without_room_the_changes_become_one_read_of_every_file() {
    let (dir, db) = open_db();
    let names = library();
    add(&db, &names);
    let window = |pressed: bool| names::refresh_search_index_unless_busy(&db, pressed, &|| false).unwrap();
    {
        let _full = Free::of(25 << 20);
        let mut index = IncrementalLocalIndex::new();
        for _ in 0..3 {
            assert_eq!(index.refresh(&db).unwrap(), 0);
            assert_eq!(waiting(&dir), [""]);
            add(&db, &[("late".into(), "late report.txt".into())]);
            db.delete_file("late").unwrap();
        }
        assert_eq!(window(false), SearchIndexRefresh::NoRoom);
        assert_eq!(window(true), SearchIndexRefresh::NoRoom);
        assert!(!search_index_built(&db));
        assert_eq!(rows(&dir)[0], 0);
    }
    assert_eq!(window(false), SearchIndexRefresh::Done);
    assert_as_in_memory(&db, "room again");
}

/// A library that comes into a whole index takes the room a build does: it asks for it too. A few changes do not.
#[test]
fn a_library_that_comes_in_asks_for_room_as_a_build_does() {
    let (dir, db) = open_db();
    add(&db, &reference_names(20));
    names::refresh(&db, &|| false).unwrap();
    {
        let _full = Free::of(25 << 20);
        add(&db, &[("one".into(), "one more.txt".into())]);
        assert_eq!(names::refresh(&db, &|| false).unwrap(), 1);
        add(&db, &reference_names(1_200));
        assert!(names::refresh(&db, &|| false).unwrap_err().is::<names::PutOff>());
        assert_eq!(waiting(&dir), [""]);
        assert!(search_index_built(&db), "what is there is still searched");
        assert_eq!(rows(&dir)[0], 21);
    }
    names::refresh(&db, &|| false).unwrap();
    assert_as_in_memory(&db, "room again");
}

/// A folder of many files that is renamed or deleted brings no new names: the index follows on a disk that is nearly
/// full too, and the changes after it are not held up.
#[test]
fn a_large_folder_that_is_renamed_or_deleted_asks_for_no_room() {
    let (dir, db) = open_db();
    let inside = |folder: &str| -> Vec<(String, String)> {
        let names = reference_names(1_200).into_iter();
        names.map(|(id, name)| (id, format!("{folder}/{name}"))).collect()
    };
    add(&db, &inside("before"));
    names::refresh(&db, &|| false).unwrap();
    let _full = Free::of(25 << 20);
    add(&db, &inside("after"));
    assert_eq!(waiting(&dir).len(), 1_200);
    names::refresh(&db, &|| false).unwrap();
    assert!(waiting(&dir).is_empty());
    assert_as_in_memory(&db, "a renamed folder");

    for (id, _) in inside("after") {
        db.delete_file(&id).unwrap();
    }
    add(&db, &[("one".into(), "one more.txt".into())]);
    names::refresh(&db, &|| false).unwrap();
    assert!(waiting(&dir).is_empty());
    assert_eq!(rows(&dir)[0], 1);
    assert_as_in_memory(&db, "a deleted folder");
}

/// The numbers are kept through a refresh without reading a bucket; only a name that left with its file takes the
/// numbers of its buckets along, and the read of those makes them again.
#[test]
fn a_refresh_keeps_the_numbers_and_a_delete_takes_only_its_buckets() {
    let (_dir, db) = open_db();
    let mut names = library();
    add(&db, &names);
    names::refresh(&db, &|| false).unwrap();
    let scan = || BucketDigests::scan(&build_local_index(&db).unwrap());
    assert!(names::known_digests(&db).unwrap() == scan(), "made with the names");

    names[3].1 = "another name for it.pdf".into();
    names.push(("added".into(), "an added report.txt".into()));
    add(&db, &names);
    names::refresh(&db, &|| false).unwrap();
    let before = names::known_digests(&db).unwrap();
    assert!(before == scan(), "a rename and a new file");

    db.delete_file("added").unwrap();
    let left = names::known_digests(&db).unwrap();
    let buckets = names::bucketing();
    let gone: BTreeSet<u32> = ["an", "added", "report", "txt"]
        .iter()
        .map(|word| buckets.shard_for_token(word))
        .chain([buckets.shard_for_file("added")])
        .collect();
    for bucket in 0..buckets.num_shards() {
        let expected = if gone.contains(&bucket) {
            None
        } else {
            before.get(bucket)
        };
        assert_eq!(left.get(bucket), expected, "bucket {bucket}");
    }
    assert_eq!(db.search_name_count().unwrap(), names.len() - 1);
    names::refresh(&db, &|| false).unwrap();
    assert!(names::digests(&db).unwrap() == scan());
    assert!(names::known_digests(&db).unwrap() == scan(), "and kept");
}

/// Several buckets read in one go are what each is on its own, and core makes the pages of the whole index of them.
#[test]
fn buckets_read_together_give_the_pages_of_the_whole_index() {
    let (_dir, db) = open_db();
    add(&db, &library());
    names::refresh(&db, &|| false).unwrap();
    let whole = build_local_index(&db).unwrap().index;
    let asked: Vec<_> = (0..whole.num_shards()).map(|bucket| (bucket, None)).collect();
    let numbers = BucketDigests::scan(&build_local_index(&db).unwrap());
    let master = beebeeb_core::kdf::MasterKey::from_bytes([3; 32]);
    for (read, (bucket, _)) in names::read_buckets(&db, &asked).unwrap().iter().zip(&asked) {
        assert_eq!(read.number, numbers.get(*bucket), "bucket {bucket}");
        let mut one = names::bucketing();
        read.put_in(&mut one);
        let only = BTreeSet::from([*bucket]);
        let sizes = |index: &beebeeb_core::search_index::SearchIndex| -> Vec<(u32, usize)> {
            let pages = index.encrypt_buckets(&master, &only).unwrap();
            pages.iter().map(|page| (page.page, page.blob.len())).collect()
        };
        assert_eq!(sizes(&one), sizes(&whole), "bucket {bucket}");
    }
}

/// A number is only taken for the names it was made of: with another number asked for, or a mark that is gone, the
/// bucket counts as changed.
#[test]
fn a_bucket_that_changed_has_no_number() {
    let (dir, db) = open_db();
    add(&db, &reference_names(40));
    names::refresh(&db, &|| false).unwrap();
    let other = names::read_buckets(&db, &[(5, Some(1)), (6, None)]).unwrap();
    assert_eq!(other[0].number, None);
    assert!(other[1].number.is_some());

    let conn = Connection::open(dir.path().join("state.db")).unwrap();
    conn.execute("DELETE FROM search_buckets WHERE bucket IN (5, 6)", [])
        .unwrap();
    let both = (1 << 5) | (1 << 6);
    let mark = db.mark_search_buckets(both).unwrap();
    conn.execute("DELETE FROM search_buckets WHERE bucket = 5", []).unwrap();
    assert_eq!(db.put_search_bucket_numbers(&mark, &[(5, 7), (6, 7)]).unwrap(), 1 << 6);
    let numbers = db.search_bucket_numbers(7).unwrap();
    assert_eq!((numbers[5], numbers[6]), (None, Some(7)));
}

/// The tables as a test build made them first: they are made again, with the triggers of now, and read whole.
#[test]
fn the_first_form_of_the_tables_is_made_again() {
    let (dir, db) = open_db();
    add(&db, &library());
    names::refresh(&db, &|| false).unwrap();
    drop(db);
    let path = dir.path().join("state.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "DROP TABLE search_names;
             CREATE TABLE search_names (file_id TEXT PRIMARY KEY, normalized TEXT NOT NULL, tokens TEXT, lower TEXT,
                 buckets INTEGER NOT NULL, shared INTEGER NOT NULL) WITHOUT ROWID;
             INSERT INTO search_names VALUES ('gone', 'gone', NULL, NULL, 1, 0);
             CREATE TRIGGER owned_key_records_search_delete AFTER DELETE ON owned_key_records
             BEGIN INSERT INTO search_dirty (file_id) VALUES (OLD.file_id); END;",
        )
        .unwrap();
    let db = StateDb::open(&path).unwrap();
    assert!(!search_index_built(&db));
    assert_eq!(rows(&dir)[0], 0);
    names::refresh(&db, &|| false).unwrap();
    assert_as_in_memory(&db, "made again");
    db.delete_file("odd-01").unwrap();
    let triggers: i64 = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND instr(sql, 'search_dirty') > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(triggers, 9);
}

/// A name that is hidden for a blocked key comes back when the key record goes, one at a time or all at once: no
/// trigger says so.
#[test]
fn a_name_hidden_for_a_blocked_key_comes_back_when_the_record_goes() {
    let (dir, db) = open_db();
    add(&db, &reference_names(5));
    let ids: Vec<String> = reference_names(5).into_iter().map(|(id, _)| id).collect();
    let block = |id: &str| {
        let mut record = OwnedKeyRecord {
            file_id: id.into(),
            ..Default::default()
        };
        record.blocked_fingerprint = Some(record.fingerprint());
        db.put_owned_key_record(&record).unwrap();
    };
    ids[..4].iter().for_each(|id| block(id));
    names::refresh(&db, &|| false).unwrap();
    assert_eq!((db.search_name_count().unwrap(), rows(&dir)[3]), (1, 4));

    let conn = Connection::open(dir.path().join("state.db")).unwrap();
    conn.execute("DELETE FROM owned_key_records WHERE file_id = ?1", [&ids[0]])
        .unwrap();
    assert!(waiting(&dir).is_empty(), "nothing said so");
    assert_eq!(names::refresh(&db, &|| false).unwrap(), 1);
    assert_eq!((db.search_name_count().unwrap(), rows(&dir)[3]), (2, 3));

    // As the version before this one empties an account: all key records at once, `files` later or not at all.
    conn.execute("DELETE FROM owned_key_records", []).unwrap();
    assert_eq!(names::refresh(&db, &|| false).unwrap(), 3);
    assert_eq!((db.search_name_count().unwrap(), rows(&dir)[3]), (5, 0));
    assert_as_in_memory(&db, "every key record gone");
    assert_eq!(names::refresh(&db, &|| false).unwrap(), 0);
}

/// Whether a key record is blocked is answered from the index of the blocked ones, never by reading the records.
#[test]
fn a_blocked_key_is_looked_for_in_its_own_index() {
    let (dir, db) = open_db();
    assert!(!db.has_blocked_key_record().unwrap());
    let conn = Connection::open(dir.path().join("state.db")).unwrap();
    let sql: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'idx_owned_keys_blocked'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let blocked = sql.split_once("WHERE ").unwrap().1;
    let plan = |query: &str| -> String {
        conn.query_row(&format!("EXPLAIN QUERY PLAN {query}"), [], |row| row.get(3))
            .unwrap()
    };
    let any = plan(&format!("SELECT 1 FROM owned_key_records WHERE {blocked}"));
    assert!(any.contains("idx_owned_keys_blocked"), "{any}");
    let one = plan(&format!(
        "SELECT 1 FROM owned_key_records INDEXED BY idx_owned_keys_blocked WHERE file_id = 'a' AND {blocked}"
    ));
    assert!(one.contains("SEARCH") && one.contains("file_id=?"), "{one}");
}

/// A build that was told to stop goes on at the next refresh.
#[test]
fn a_build_that_was_stopped_does_not_wait() {
    let (_dir, db) = open_db();
    add(&db, &reference_names(50));
    let asked = std::cell::Cell::new(0);
    let stop = || {
        asked.set(asked.get() + 1);
        asked.get() > 2
    };
    assert!(names::refresh(&db, &stop).is_err());
    assert!(!search_index_built(&db), "stopped in the walk");
    assert_eq!(names::refresh(&db, &|| false).unwrap(), 50);
}
