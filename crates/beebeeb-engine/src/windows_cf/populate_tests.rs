//! dc-164 (task dc-086: 41,510 rows, one `CfCreatePlaceholders` call and two commits per row, nothing in Explorer until
//! the whole list was in). On real Windows, on a QA sync root: one create call per folder batch, and the placeholders of
//! the top folders exist while the first pull is still writing rows.
use super::*;
use crate::state_db::{FileContractState, FileEntry, FileStatus, ItemKind, Namespace, PinState, StateDb};
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Storage::CloudFilters::{
    CF_CALLBACK_REGISTRATION, CF_CALLBACK_TYPE_NONE, CF_CONNECT_FLAG_NONE, CF_CONNECTION_KEY, CfConnectSyncRoot,
    CfDisconnectSyncRoot,
};
use windows::core::PCWSTR;

struct Root {
    connected: Option<CF_CONNECTION_KEY>,
    db: std::sync::Arc<StateDb>,
    root: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

impl Root {
    /// A registered scratch root, connected with no callbacks (as the running app is connected).
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let db = std::sync::Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        crate::windows_cf::register_test_sync_root(&root).unwrap();
        let table = [CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NONE,
            Callback: None,
        }];
        let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: the path and the table outlive the call; no callback is registered.
        let key = unsafe { CfConnectSyncRoot(PCWSTR(root_wide.as_ptr()), table.as_ptr(), None, CF_CONNECT_FLAG_NONE) }
            .expect("connect the scratch root");
        Self {
            connected: Some(key),
            db,
            root,
            _temp: temp,
        }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if let Some(key) = self.connected.take() {
            // SAFETY: the key of the connection made in `new`, disconnected once.
            let _ = unsafe { CfDisconnectSyncRoot(key) };
        }
        crate::windows_cf::unregister_any_sync_root(&self.root).unwrap();
    }
}

/// A cloud-only row (file id = its path), as the pull writes it.
fn track(db: &StateDb, rel: &str, kind: ItemKind) {
    db.upsert_file(&FileEntry {
        file_id: rel.into(),
        path: rel.into(),
        status: FileStatus::CloudOnly,
        size_bytes: if kind == ItemKind::File { 1234 } else { 0 },
        modified_at: 1_700_000_000,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: kind.clone(),
    })
    .unwrap();
    db.set_file_contract_state(&FileContractState {
        file_id: rel.into(),
        namespace: Namespace::MyFiles,
        parent_id: None,
        shared_root_id: None,
        share_id: None,
        owner_email: None,
        permission_bits: 1,
        item_kind: kind,
        content_type: None,
        current_version: 1,
        current_object_version_id: None,
        local_base_version: 1,
        local_hash: None,
        cache_path: None,
        cache_bytes: 0,
        pin_state: PinState::Inherit,
        inherited_pin_state: PinState::Unpinned,
        last_sync_at: 1,
    })
    .unwrap();
}

#[test]
fn populate_mints_each_folder_batch_in_one_create_call() {
    let r = Root::new();
    track(&r.db, "a.txt", ItemKind::File);
    track(&r.db, "b.txt", ItemKind::File);
    for d in 0..3 {
        track(&r.db, &format!("dir{d}"), ItemKind::Folder);
        for f in 0..40 {
            track(&r.db, &format!("dir{d}/file{f}.bin"), ItemKind::File);
        }
    }
    track(&r.db, "big", ItemKind::Folder);
    for f in 0..=MINT_BATCH {
        track(&r.db, &format!("big/file{f}.bin"), ItemKind::File);
    }
    let rows = 2 + 3 * 41 + 1 + MINT_BATCH + 1;

    let mut memo = PlacedMemo::default();
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!((s.rows, s.created, s.create_errors), (rows, rows, 0), "{s:?}");
    // The root (2 files, 4 folders), dir0..dir2, and `big` in two (MINT_BATCH + 1 rows).
    assert_eq!(s.create_calls, 1 + 3 + 2, "one create call per folder batch: {s:?}");
    for rel in ["a.txt", "dir2", "dir2\\file39.bin", "big\\file0.bin"] {
        assert!(
            placeholders::is_cloud_placeholder(&r.root.join(rel)),
            "{rel} is a placeholder"
        );
    }
    let last = format!("big\\file{MINT_BATCH}.bin");
    assert!(placeholders::is_cloud_placeholder(&r.root.join(last)));

    // The next pass finds them all and calls nothing.
    let again = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!((again.create_calls, again.created), (0, 0), "{again:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn populate_early_placeholders_for_a_folder_exist_before_the_pull_ends() {
    const FOLDERS: usize = 12;
    const PER_FOLDER: usize = 500;
    const EVERY: usize = 200;
    let r = Root::new();
    let (db, root) = (r.db.clone(), r.root.clone());
    let early = EarlyPasses::start_with(std::time::Duration::from_millis(10), move || {
        Some(populate_placeholders_in(
            &db,
            &root,
            &mut PlacedMemo::default(),
            Mode::Early,
        ))
    });

    // The first pull: top level first (as `order_snapshot_nodes` orders it), committed every EVERY rows.
    let (db, root) = (r.db.clone(), r.root.clone());
    let total = FOLDERS * (PER_FOLDER + 1);
    let seen_at = std::thread::spawn(move || {
        let mut rels: Vec<(String, ItemKind)> = (0..FOLDERS).map(|d| (format!("top{d}"), ItemKind::Folder)).collect();
        for d in 0..FOLDERS {
            rels.extend((0..PER_FOLDER).map(|f| (format!("top{d}/file{f}.bin"), ItemKind::File)));
        }
        let mut seen_at = None;
        let mut batch = db.write_batch(EVERY).unwrap();
        for (written, (rel, kind)) in rels.into_iter().enumerate() {
            if written > 0 {
                batch
                    .row_done(|rows| {
                        if seen_at.is_none() && placeholders::is_cloud_placeholder(&root.join("top0")) {
                            seen_at = Some(rows);
                        }
                    })
                    .unwrap();
            }
            track(&db, &rel, kind);
        }
        batch.finish().unwrap();
        seen_at
    })
    .join()
    .unwrap();
    early.stop().await;

    let seen_at = seen_at.expect("a top folder's placeholder appeared while the pull wrote rows");
    assert!(seen_at < total, "seen after {seen_at} of {total} rows");
    // No folder became a plain directory where its placeholder belongs.
    for d in 0..FOLDERS {
        assert!(
            placeholders::is_cloud_placeholder(&r.root.join(format!("top{d}"))),
            "top{d}"
        );
    }
    // The tick's pass after the pull places the rest.
    let s = populate_placeholders(&r.db, &r.root, &mut PlacedMemo::default());
    assert_eq!(s.create_errors + s.ensure_dir_errors + s.name_check_errors, 0, "{s:?}");
    assert_eq!(s.created + s.already_existed, total, "{s:?}");
}

#[test]
fn a_folder_that_went_is_made_again_only_after_the_journal_was_read() {
    let r = Root::new();
    track(&r.db, "gone", ItemKind::Folder);
    track(&r.db, "gone/a.txt", ItemKind::File);
    let (folder, file) = (r.root.join("gone"), r.root.join("gone\\a.txt"));
    let mut memo = PlacedMemo::default();
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!(s.created, 2, "{s:?}");

    let journal = crate::watcher::follow_the_journal_for_test(&r.root);
    std::fs::remove_dir_all(&folder).unwrap();
    // Nobody read the journal since: the folder may have been deleted, so it waits, however often the pass looks.
    for look in 0..2 {
        let s = populate_placeholders(&r.db, &r.root, &mut memo);
        assert_eq!((s.created, s.deferred), (0, 2), "look {look}: {s:?}");
        assert!(!folder.exists(), "look {look}: nothing is made");
    }
    // The journal was read, and named no folder: both come back.
    journal.taken(journal.begins());
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!(s.created, 2, "{s:?}");
    assert!(placeholders::is_cloud_placeholder(&folder) && placeholders::is_cloud_placeholder(&file));

    // No loop reads the journal: there is nothing to wait for.
    drop(journal);
    std::fs::remove_dir_all(&folder).unwrap();
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!(s.created, 2, "{s:?}");
    assert!(placeholders::is_cloud_placeholder(&folder) && placeholders::is_cloud_placeholder(&file));
}

#[test]
fn a_folder_that_went_is_not_made_by_putting_protected_items_back() {
    let r = Root::new();
    track(&r.db, "gone", ItemKind::Folder);
    track(&r.db, "gone/a.txt", ItemKind::File);
    let (folder, file) = (r.root.join("gone"), r.root.join("gone\\a.txt"));
    let mut memo = PlacedMemo::default();
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!(s.created, 2, "{s:?}");

    let journal = crate::watcher::follow_the_journal_for_test(&r.root);
    std::fs::remove_dir_all(&folder).unwrap();
    let s = restore_with(&r.db, &r.root, &mut memo);
    assert_eq!((s.created, s.deferred), (0, 2), "{s:?}");
    assert!(!folder.exists(), "nothing is made");
    assert!(!memo.is_whole, "the next pass looks at everything");

    // The journal was read, and named no folder: the tick's pass makes both.
    journal.taken(journal.begins());
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!(s.created, 2, "{s:?}");
    assert!(placeholders::is_cloud_placeholder(&folder) && placeholders::is_cloud_placeholder(&file));
}

#[test]
fn what_is_in_backups_is_put_back_without_the_journal() {
    let r = Root::new();
    track(&r.db, "Backups", ItemKind::Folder);
    track(&r.db, "Backups/PC", ItemKind::Folder);
    track(&r.db, "Backups/PC/a.txt", ItemKind::File);
    let role = Some(beebeeb_types::backup::SystemRole::BackupsRoot);
    assert!(r.db.set_system_role("Backups", role).unwrap());
    let (folder, file) = (r.root.join("Backups\\PC"), r.root.join("Backups\\PC\\a.txt"));
    let mut memo = PlacedMemo::default();
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!(s.created, 3, "{s:?}");

    // Followed, and never read.
    let _journal = crate::watcher::follow_the_journal_for_test(&r.root);
    // A file in Backups is read only, and would not let itself be removed.
    let mut writable = std::fs::metadata(&file).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    writable.set_readonly(false);
    std::fs::set_permissions(&file, writable).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    let s = restore_with(&r.db, &r.root, &mut memo);
    assert_eq!((s.created, s.deferred), (2, 0), "{s:?}");
    assert!(placeholders::is_cloud_placeholder(&folder) && placeholders::is_cloud_placeholder(&file));
}

/// The row `file_id` at `path` from now on, with no line that says where its entry is.
fn rename_row(db: &StateDb, file_id: &str, path: &str) {
    let mut row = db.get_file(file_id).unwrap().unwrap();
    row.path = path.into();
    db.upsert_file(&row).unwrap();
    db.forget_moved_place(file_id).unwrap();
}

#[test]
fn an_entry_listed_in_another_case_is_skipped_on_the_second_pass() {
    let r = Root::new();
    track(&r.db, "a.txt", ItemKind::File);
    track(&r.db, "b.txt", ItemKind::File);
    let s = populate_placeholders(&r.db, &r.root, &mut PlacedMemo::default());
    assert_eq!(s.created, 2, "{s:?}");
    rename_row(&r.db, "a.txt", "A.TXT");

    let mut memo = PlacedMemo::default();
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!((s.visited, s.already_existed, s.create_calls), (2, 2, 0), "{s:?}");
    // Only the name that differs from the row's own is kept as text.
    assert_eq!((memo.placed.rows.len(), memo.placed.other_names.len()), (2, 1));
    let listed = memo.placed.listed_name("a.txt", "A.TXT", "A.TXT");
    assert_eq!(listed.as_deref(), Some(std::ffi::OsStr::new("a.txt")));

    // The name is carried from pass to pass.
    for look in 0..2 {
        let s = populate_placeholders(&r.db, &r.root, &mut memo);
        assert_eq!((s.visited, s.create_calls, s.created), (0, 0, 0), "look {look}: {s:?}");
    }
    // The listing decides, not the memory: an entry that is gone is made again.
    std::fs::remove_file(r.root.join("a.txt")).unwrap();
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!((s.visited, s.created), (1, 1), "{s:?}");
}

#[test]
fn a_row_whose_path_changed_is_not_taken_for_placed() {
    let mut placed = Placed::default();
    placed.put("id", "dir/a.txt", "a.txt", std::ffi::OsStr::new("A.txt"));
    assert!(placed.is_at("id", "dir/a.txt"));
    assert!(!placed.is_at("id", "dir/b.txt") && !placed.is_at("other", "dir/a.txt"));
    assert_eq!(placed.listed_name("id", "dir/b.txt", "b.txt"), None);
    // Placed at its new path under its own name: the other name is gone.
    placed.put("id", "dir/b.txt", "b.txt", std::ffi::OsStr::new("b.txt"));
    assert_eq!(placed.listed_name("id", "dir/a.txt", "a.txt"), None);
    let listed = placed.listed_name("id", "dir/b.txt", "b.txt");
    assert_eq!(listed.as_deref(), Some(std::ffi::OsStr::new("b.txt")));
    assert!(placed.other_names.is_empty());

    let r = Root::new();
    track(&r.db, "a.txt", ItemKind::File);
    track(&r.db, "b.txt", ItemKind::File);
    let mut memo = PlacedMemo::default();
    populate_placeholders(&r.db, &r.root, &mut memo);
    rename_row(&r.db, "a.txt", "c.txt");
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!(s.visited, 1, "only the row with the new path is asked: {s:?}");
}

#[test]
fn a_forgotten_row_is_asked_again() {
    let r = Root::new();
    track(&r.db, "a.txt", ItemKind::File);
    track(&r.db, "b.txt", ItemKind::File);
    let mut memo = PlacedMemo::default();
    populate_placeholders(&r.db, &r.root, &mut memo);
    memo.placed.forget("a.txt");
    assert!(!memo.placed.is_at("a.txt", "a.txt") && memo.placed.is_at("b.txt", "b.txt"));
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!((s.visited, s.already_existed, s.create_calls), (1, 1, 0), "{s:?}");
    // Found, so placed again.
    let s = populate_placeholders(&r.db, &r.root, &mut memo);
    assert_eq!(s.visited, 0, "{s:?}");
}

/// A cloud-only file in the folder row `parent`.
fn track_in(db: &StateDb, parent: &str, rel: &str) {
    let entry = FileEntry {
        file_id: rel.into(),
        path: rel.into(),
        status: FileStatus::CloudOnly,
        size_bytes: 1234,
        modified_at: 1_700_000_000,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: Some(parent.into()),
        item_kind: ItemKind::File,
    };
    db.upsert_file_with_contract(&entry, |contract| {
        contract.parent_id = Some(parent.into());
        contract.item_kind = ItemKind::File;
    })
    .unwrap();
}

fn around(paths: &[&std::path::Path]) -> Scope {
    Scope::Around(paths.iter().map(|path| path.to_path_buf()).collect())
}

/// A root with the folder `d`, the file `d/a.txt` and the file `top.txt`, all placed by a pass over everything.
fn placed_root() -> (Root, PlacedMemo) {
    let r = Root::new();
    track(&r.db, "d", ItemKind::Folder);
    track_in(&r.db, "d", "d/a.txt");
    track(&r.db, "top.txt", ItemKind::File);
    let mut memo = PlacedMemo::default();
    // Nothing was looked at yet: the few places asked for become everything.
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[]));
    assert!(!ran.narrow && !ran.retry && memo.is_whole, "{ran:?}");
    assert!(placeholders::is_cloud_placeholder(&r.root.join("d\\a.txt")));
    (r, memo)
}

#[test]
fn a_path_no_row_can_answer_for_asks_for_everything() {
    let (r, memo) = placed_root();
    let rows = |path: &std::path::Path| rows_around(&r.db, &r.root, &memo, &[path.to_path_buf()].into());
    let ids = |found: Option<RowsAround>| -> Vec<String> {
        let mut ids: Vec<_> = found.expect("rows").rows.into_iter().map(|(row, _)| row.file_id).collect();
        ids.sort();
        ids
    };
    assert!(rows(&r.root.join("none\\x.txt")).is_none(), "a folder without a row");
    assert!(rows(std::path::Path::new("C:\\elsewhere\\x.txt")).is_none(), "not in the sync folder");
    assert_eq!(ids(rows(&r.root.join("d\\x.txt"))), ["d/a.txt"]);
    assert_eq!(ids(rows(&r.root)), ["d", "top.txt"]);
    assert_eq!(ids(rows(&r.root.join("d"))), ["d", "d/a.txt", "top.txt"]);

    // A folder whose row was written: its rows and all below it are among the rows, a parent before what is in it.
    r.db.set_status("d", FileStatus::Local).unwrap();
    let found = ids(rows(&r.root.join("top.txt")));
    assert_eq!(found, ["d", "d/a.txt", "top.txt"]);
}

#[test]
fn a_pass_before_the_first_walk_ended_is_not_whole() {
    let r = Root::new();
    track(&r.db, "new.txt", ItemKind::File);
    track(&r.db, "old.txt", ItemKind::File);
    let mut memo = PlacedMemo::default();
    // As while the walk is owed: only what came in since the start.
    let s = populate_only(&r.db, &r.root, &mut memo, Mode::Full, Some(["new.txt".to_string()].into()), None);
    assert_eq!((s.created, s.whole), (1, false), "{s:?}");
    assert!(!memo.is_whole);
    let s = populate_only(&r.db, &r.root, &mut memo, Mode::Full, None, None);
    assert_eq!((s.created, s.whole), (1, true), "{s:?}");
}

#[test]
fn a_written_row_is_looked_at_in_two_passes_and_one_written_since_is_kept() {
    let (r, mut memo) = placed_root();
    assert!(r.db.files_touched().unwrap().unwrap().ids.is_empty(), "the premise");
    track(&r.db, "b.txt", ItemKind::File);
    let (first, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[]));
    assert!(first.narrow && !first.retry && first.rows == 1, "{first:?}");
    assert!(placeholders::is_cloud_placeholder(&r.root.join("b.txt")));

    // Written after the first pass read its rows, as during it.
    track(&r.db, "c.txt", ItemKind::File);
    let (second, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[]));
    assert!(second.narrow && second.rows == 2, "{second:?}");
    assert!(placeholders::is_cloud_placeholder(&r.root.join("c.txt")));
    assert_eq!(r.db.files_touched().unwrap().unwrap().ids, ["c.txt"]);
    let (third, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[]));
    assert_eq!((third.narrow, third.rows), (true, 1), "{third:?}");
    assert!(r.db.files_touched().unwrap().unwrap().ids.is_empty());
}

#[test]
fn a_pass_over_a_few_places_that_left_work_is_followed_by_one_over_everything() {
    let (r, mut memo) = placed_root();
    track(&r.db, "gone", ItemKind::Folder);
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &Scope::All);
    assert!(!ran.retry && memo.is_whole, "{ran:?}");

    let journal = crate::watcher::follow_the_journal_for_test(&r.root);
    std::fs::remove_dir(r.root.join("gone")).unwrap();
    let (waits, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[&r.root]));
    assert!(waits.narrow && waits.retry && !memo.is_whole, "{waits:?}");
    assert!(!r.root.join("gone").exists());
    journal.taken(journal.begins());
    let (all, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[]));
    assert!(!all.narrow && !all.retry, "{all:?}");
    assert!(placeholders::is_cloud_placeholder(&r.root.join("gone")));
}

#[test]
fn what_went_comes_back_after_its_folder_alone_was_named() {
    let (r, mut memo) = placed_root();
    let file = r.root.join("d\\a.txt");
    std::fs::remove_file(&file).unwrap();
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[&r.root.join("d")]));
    assert!(ran.narrow && !ran.retry, "{ran:?}");
    assert!(placeholders::is_cloud_placeholder(&file));

    // A folder: with what is in it, so everything is looked at.
    std::fs::remove_dir_all(r.root.join("d")).unwrap();
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[&r.root]));
    assert!(!ran.narrow, "{ran:?}");
    assert!(placeholders::is_cloud_placeholder(&file));
}

/// A folder row with a parent and an item kind, as the pull writes it.
fn track_folder_in(db: &StateDb, parent: Option<&str>, rel: &str) {
    let entry = FileEntry {
        file_id: rel.into(),
        path: rel.into(),
        status: FileStatus::CloudOnly,
        size_bytes: 0,
        modified_at: 1_700_000_000,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: parent.map(str::to_string),
        item_kind: ItemKind::Folder,
    };
    db.upsert_file_with_contract(&entry, |contract| {
        contract.parent_id = parent.map(str::to_string);
        contract.item_kind = ItemKind::Folder;
    })
    .unwrap();
}

/// A file row with a parent, as the pull writes it.
fn track_file_in(db: &StateDb, parent: Option<&str>, rel: &str) {
    let entry = FileEntry {
        file_id: rel.into(),
        path: rel.into(),
        status: FileStatus::CloudOnly,
        size_bytes: 1234,
        modified_at: 1_700_000_000,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: parent.map(str::to_string),
        item_kind: ItemKind::File,
    };
    db.upsert_file_with_contract(&entry, |contract| {
        contract.parent_id = parent.map(str::to_string);
        contract.item_kind = ItemKind::File;
    })
    .unwrap();
}

#[test]
fn a_renamed_folder_runs_narrow_and_leaves_nothing() {
    let (r, mut memo) = placed_root();
    for n in 0..20 {
        track_file_in(&r.db, Some("d"), &format!("d/f{n}.txt"));
    }
    let (all, _) = passes_in(&r.db, &r.root, &mut memo, &Scope::All);
    assert!(!all.retry && memo.is_whole, "{all:?}");
    std::fs::rename(r.root.join("d"), r.root.join("e")).unwrap();
    // The folder keeps its id; its path and the paths below it change. Its entry is at its new place already.
    rename_row(&r.db, "d", "e");
    rename_row(&r.db, "d/a.txt", "e/a.txt");
    for n in 0..20 {
        rename_row(&r.db, &format!("d/f{n}.txt"), &format!("e/f{n}.txt"));
    }

    // The written rows are looked at in two passes.
    for look in 0..2 {
        let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[&r.root.join("e")]));
        assert!(ran.narrow && !ran.retry && ran.left == 0 && memo.is_whole, "look {look}: {ran:?}");
    }
    assert!(r.db.files_touched().unwrap().unwrap().ids.is_empty(), "nothing left to look at");
    assert!(placeholders::is_cloud_placeholder(&r.root.join("e")));
    assert!(placeholders::is_cloud_placeholder(&r.root.join(r"e\f19.txt")));
}

#[test]
fn a_new_folder_with_files_runs_narrow_and_makes_both() {
    let (r, mut memo) = placed_root();
    track_folder_in(&r.db, None, "new");
    track_file_in(&r.db, Some("new"), "new/a.txt");
    track_file_in(&r.db, Some("new"), "new/b.txt");
    // And one in a folder that is there.
    track_folder_in(&r.db, Some("d"), "d/in");
    track_file_in(&r.db, Some("d/in"), "d/in/c.txt");
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[&r.root]));
    assert!(ran.narrow && !ran.retry && ran.left == 0 && memo.is_whole, "{ran:?}");
    assert!(placeholders::is_cloud_placeholder(&r.root.join(r"d\in")));
    assert!(placeholders::is_cloud_placeholder(&r.root.join(r"d\in\c.txt")));
    assert!(placeholders::is_cloud_placeholder(&r.root.join("new")));
    assert!(placeholders::is_cloud_placeholder(&r.root.join(r"new\a.txt")));
    assert!(placeholders::is_cloud_placeholder(&r.root.join(r"new\b.txt")));
}

#[test]
fn a_written_folder_comes_with_every_folder_below_it() {
    let (r, mut memo) = placed_root();
    track_folder_in(&r.db, Some("d"), "d/in");
    track_folder_in(&r.db, Some("d/in"), "d/in/deep");
    track_file_in(&r.db, Some("d/in/deep"), "d/in/deep/c.txt");
    let (all, _) = passes_in(&r.db, &r.root, &mut memo, &Scope::All);
    assert!(!all.retry && memo.is_whole, "{all:?}");
    // Only the folder itself was written, and all of it went.
    r.db.test_execute("UPDATE files SET size_bytes = 1 WHERE file_id = 'd'").unwrap();
    std::fs::remove_dir_all(r.root.join("d")).unwrap();
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[]));
    assert!(ran.narrow && !ran.retry && memo.is_whole, "{ran:?}");
    assert!(placeholders::is_cloud_placeholder(&r.root.join(r"d\a.txt")));
    assert!(placeholders::is_cloud_placeholder(&r.root.join(r"d\in\deep")));
    assert!(placeholders::is_cloud_placeholder(&r.root.join(r"d\in\deep\c.txt")));
}

#[test]
fn an_item_that_waits_for_its_name_is_looked_at_in_every_pass_over_a_few_places() {
    let (r, mut memo) = placed_root();
    let mut row = r.db.get_file("top.txt").unwrap().unwrap();
    row.path = "b.txt".into();
    r.db.upsert_file(&row).unwrap();
    r.db.moved_place_waits("top.txt", Some(crate::state_db::PlaceWait::NameTaken), i64::MAX)
        .unwrap();
    let (all, _) = passes_in(&r.db, &r.root, &mut memo, &Scope::All);
    assert!(!all.retry && memo.is_whole, "{all:?}");

    track(&r.db, "c.txt", ItemKind::File);
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[]));
    assert!(ran.narrow && ran.rows == 2 && memo.is_whole, "{ran:?}");
    assert!(placeholders::is_cloud_placeholder(&r.root.join("c.txt")));
    assert!(placeholders::is_cloud_placeholder(&r.root.join("top.txt")) && !r.root.join("b.txt").exists());

    // It waits no longer and has no entry any more: it gets one where its row is.
    std::fs::remove_file(r.root.join("top.txt")).unwrap();
    r.db.forget_moved_place("top.txt").unwrap();
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[]));
    assert!(ran.narrow && !ran.retry, "{ran:?}");
    assert!(placeholders::is_cloud_placeholder(&r.root.join("b.txt")));
}

#[test]
fn more_than_five_thousand_rows_run_over_everything() {
    let (r, mut memo) = placed_root();
    for n in 0..5_000 {
        track_file_in(&r.db, Some("d"), &format!("d/f{n}.txt"));
    }
    let (all, _) = passes_in(&r.db, &r.root, &mut memo, &Scope::All);
    assert!(!all.retry && memo.is_whole, "{all:?}");
    r.db.set_status("d", FileStatus::Local).unwrap();
    let found = rows_around(&r.db, &r.root, &memo, &[r.root.join("top.txt")].into());
    assert!(found.is_none(), "more rows than the limit look at everything");
}

#[test]
fn a_refused_name_runs_narrow() {
    let (r, mut memo) = placed_root();
    track_file_in(&r.db, None, "bad:name.txt");
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[&r.root]));
    assert!(ran.narrow && !ran.retry && ran.left == 0, "{ran:?}");
    assert!(!placeholders::is_cloud_placeholder(&r.root.join("bad:name.txt")));
}

#[test]
fn a_missing_moved_place_runs_over_everything() {
    let (r, mut memo) = placed_root();
    track(&r.db, "a.txt", ItemKind::File);
    r.db.set_moved_place("a.txt", None, "a.txt").unwrap();
    r.db.moved_place_waits("a.txt", Some(crate::state_db::PlaceWait::Missing), 0)
        .unwrap();
    let found = rows_around(&r.db, &r.root, &memo, &[r.root.join("top.txt")].into());
    assert!(found.is_none(), "a line that waits for a missing entry looks at everything");
    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[&r.root]));
    assert!(!ran.narrow, "{ran:?}");
}

#[test]
fn a_row_written_between_the_two_halves_is_reconciled() {
    let (r, mut memo) = placed_root();
    let rows = r.db.file_overview_rows().unwrap();
    // Written after the first read, before the reconcile.
    track_file_in(&r.db, None, "late.txt");
    let merged = rows_for_reconcile(&r.db, rows).expect("files_touched knows the written rows");
    assert!(merged.iter().any(|(row, _)| row.file_id == "late.txt"), "the row written meanwhile is in the list");
    assert_eq!(merged.len(), 4);
    let _ = &mut memo;
}

#[test]
fn a_row_whose_name_was_taken_gets_its_place_when_that_entry_left() {
    let (r, mut memo) = placed_root();
    // Its name reaches the entry of the other row, so it has none of its own.
    track_in(&r.db, "d", "d/A.TXT");
    for look in 0..2 {
        let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[]));
        assert!(ran.narrow && !ran.retry && memo.is_whole, "look {look}: {ran:?}");
    }
    let (old, new) = (r.root.join(r"d\a.txt"), r.root.join(r"d\b.txt"));
    std::fs::rename(&old, &new).unwrap();
    rename_row(&r.db, "d/a.txt", "d/b.txt");

    let (ran, _) = passes_in(&r.db, &r.root, &mut memo, &around(&[&old, &new]));
    assert!(ran.narrow && !ran.retry, "{ran:?}");
    assert!(placeholders::is_cloud_placeholder(&r.root.join(r"d\A.TXT")));
    assert!(placeholders::is_cloud_placeholder(&new));
}
