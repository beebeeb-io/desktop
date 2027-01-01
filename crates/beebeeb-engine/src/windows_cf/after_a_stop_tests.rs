//! A file cut short and the staged copy of its save, as plain files in a temp folder: no sync root is needed, since the
//! end is written through an ordinary handle.
use super::*;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Two pages and a partial third one.
const SIZE: usize = 10_000;

/// Bytes without a zero among them.
fn saved(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i as u8).wrapping_mul(31) | 1).collect()
}

/// `bytes` with zeros from `from` on.
fn cut(bytes: &[u8], from: usize) -> Vec<u8> {
    let mut cut = bytes.to_vec();
    cut[from..].fill(0);
    cut
}

fn sha(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn saved_at() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

fn write_at(path: &Path, bytes: &[u8], time: SystemTime) {
    std::fs::write(path, bytes).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

struct Pair {
    here: PathBuf,
    staged: PathBuf,
    _temp: tempfile::TempDir,
}

impl Pair {
    /// The file in its place and the staged copy, both with the time of one save.
    fn new(here: &[u8], staged: &[u8]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let pair = Self {
            here: temp.path().join("here"),
            staged: temp.path().join("staged"),
            _temp: temp,
        };
        write_at(&pair.here, here, saved_at());
        write_at(&pair.staged, staged, saved_at());
        pair
    }

    fn give(&self, hash: &str) -> End {
        give_end_back("f", &self.here, &self.staged, hash)
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(&self.here).unwrap()
    }
}

#[test]
fn a_file_cut_short_has_its_bytes_and_its_time_again() {
    for (size, from) in [(SIZE, 4096), (SIZE, 0), (8192, 4096), (8192, 0)] {
        let good = saved(size);
        let pair = Pair::new(&cut(&good, from), &good);
        let key = poison::content_key(&pair.here);
        assert!(key.is_some());
        assert_eq!(pair.give(&sha(&good)), End::Written, "{size} bytes, zeros from {from}");
        assert_eq!(pair.bytes(), good, "{size} bytes, zeros from {from}");
        assert_eq!(poison::content_key(&pair.here), key, "its time and size stay");
        assert_eq!(pair.give(&sha(&good)), End::Fine("has_its_end"), "once is enough");
    }
}

#[test]
fn other_bytes_stay() {
    let good = saved(SIZE);
    let mut other = cut(&good, 8192);
    other[100] ^= 0x80;
    let pair = Pair::new(&other, &good);
    assert_eq!(pair.give(&sha(&good)), End::Fine("other_bytes"));
    assert_eq!(pair.bytes(), other);
}

#[test]
fn a_file_written_since_stays() {
    let good = saved(SIZE);
    let broken = cut(&good, 4096);
    let pair = Pair::new(&broken, &good);
    write_at(&pair.here, &broken, saved_at() + Duration::from_secs(5));
    assert_eq!(pair.give(&sha(&good)), End::Fine("other_file"));
    assert_eq!(pair.bytes(), broken);
}

#[test]
fn a_damaged_copy_gives_nothing() {
    let good = saved(SIZE);
    let broken = cut(&good, 4096);
    let pair = Pair::new(&broken, &good);
    assert_eq!(pair.give(&sha(b"another copy")), End::Fine("copy_damaged"));
    assert_eq!(pair.bytes(), broken);
}

#[test]
fn a_file_that_ends_in_zeros_stays() {
    let zeros = cut(&saved(8192), 4096);
    let pair = Pair::new(&zeros, &zeros);
    assert_eq!(pair.give(&sha(&zeros)), End::Fine("ends_in_zeros"));
    assert_eq!(pair.bytes(), zeros);
}

#[test]
fn a_save_that_ends_in_zeros_has_what_was_lost_before_them_again() {
    let good = cut(&saved(12_288), 8192);
    let pair = Pair::new(&cut(&good, 4096), &good);
    assert_eq!(pair.give(&sha(&good)), End::Written);
    assert_eq!(pair.bytes(), good);
    assert_eq!(pair.give(&sha(&good)), End::Fine("ends_in_zeros"));
}

#[test]
fn a_file_in_use_is_left_for_later() {
    let good = saved(SIZE);
    let broken = cut(&good, 4096);
    let pair = Pair::new(&broken, &good);
    let held = std::fs::File::open(&pair.here).unwrap();
    assert_eq!(pair.give(&sha(&good)), End::Later("in_use"));
    drop(held);
    assert_eq!(pair.bytes(), broken);
    assert_eq!(pair.give(&sha(&good)), End::Written);
}

/// On a scratch QA sync root connected with no callbacks (the pattern of `repair_zero_tail_tests`): what the start
/// after a stop does with the lines of files sent while a program had them open. Every name is invented.
mod sent_while_open_on_a_sync_root {
    use super::*;
    use crate::state_db::{
        FileContractState, FileEntry, FileStatus, ItemKind, Namespace, PinState, SentWhileOpen,
    };
    use crate::windows_cf::{own_save, placeholders, upload_finalization};
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::Arc;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::CloudFilters::*;

    /// 4096 + 904: a partial last page.
    const SIZE: usize = 5000;

    fn server_bytes(seed: u8) -> Vec<u8> {
        (0..SIZE)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) | 1)
            .collect()
    }

    /// `bytes` with the last partial page stored as zeros: what a stop leaves on the disk.
    fn cut_short(bytes: &[u8]) -> Vec<u8> {
        let mut cut = bytes.to_vec();
        cut[SIZE - SIZE % 4096..].fill(0);
        cut
    }

    fn sha(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(bytes))
    }

    struct Root {
        key: CF_CONNECTION_KEY,
        db: Arc<StateDb>,
        root: PathBuf,
        _temp: tempfile::TempDir,
    }

    impl Root {
        fn connected() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("root");
            std::fs::create_dir(&root).unwrap();
            let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
            crate::windows_cf::register_test_sync_root(&root).unwrap();
            let table = [CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_NONE,
                Callback: None,
            }];
            let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            // SAFETY: the path and the table outlive the call; no callback is registered.
            let key =
                unsafe { CfConnectSyncRoot(PCWSTR(root_wide.as_ptr()), table.as_ptr(), None, CF_CONNECT_FLAG_NONE) }
                    .expect("connect the scratch root");
            Self {
                key,
                db,
                root,
                _temp: temp,
            }
        }

        /// A file of the account with agreed content `agreed` at version `version`. `in_sync`: its placeholder is marked
        /// in sync (as at a landing that could mark it); otherwise it is the placeholder a landing left unmarked.
        fn add_file(&self, id: &str, on_disk: &[u8], agreed: &[u8], version: i64, in_sync: bool) -> PathBuf {
            self.db
                .upsert_file(&FileEntry {
                    file_id: id.into(),
                    path: id.into(),
                    status: FileStatus::Local,
                    size_bytes: agreed.len() as i64,
                    modified_at: 0,
                    content_hash: None,
                    remote_updated_at: 1,
                    parent_id: None,
                    item_kind: ItemKind::File,
                })
                .unwrap();
            self.db
                .set_file_contract_state(&FileContractState {
                    file_id: id.into(),
                    namespace: Namespace::MyFiles,
                    parent_id: None,
                    shared_root_id: None,
                    share_id: None,
                    owner_email: None,
                    permission_bits: 1,
                    item_kind: ItemKind::File,
                    content_type: None,
                    current_version: version,
                    current_object_version_id: None,
                    local_base_version: version,
                    local_hash: Some(sha(agreed)),
                    cache_path: Some(String::new()),
                    cache_bytes: agreed.len() as i64,
                    pin_state: PinState::Unpinned,
                    inherited_pin_state: PinState::Unpinned,
                    last_sync_at: 1,
                })
                .unwrap();
            let path = self.root.join(id);
            std::fs::write(&path, on_disk).unwrap();
            if in_sync {
                placeholders::convert_to_unsynced_placeholder(&path, "temporary-local-id").unwrap();
                placeholders::convert_to_in_sync_placeholder(&path, id).unwrap();
            } else {
                placeholders::convert_to_unsynced_placeholder(&path, id).unwrap();
            }
            path
        }

        fn status(&self, id: &str) -> FileStatus {
            self.db.get_file(id).unwrap().unwrap().status
        }

        /// One line for `file_id` at the size and time the file has now.
        fn note(&self, id: &str, version: i64, place: &Path) {
            let (modified_ticks, size_bytes) = poison::content_key(place).expect("the file's key");
            self.db
                .record_sent_while_open(&SentWhileOpen {
                    file_id: id.into(),
                    version,
                    size_bytes,
                    modified_ticks,
                    sent_at: now_secs(),
                })
                .unwrap();
        }

        fn lines(&self) -> Vec<SentWhileOpen> {
            self.db.sent_while_open().unwrap()
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            // SAFETY: `key` came from `CfConnectSyncRoot` for this root.
            unsafe {
                let _ = CfDisconnectSyncRoot(self.key);
            }
            let _ = crate::windows_cf::unregister_any_sync_root(&self.root);
        }
    }

    #[test]
    fn a_line_is_made_at_the_landing_and_goes_at_the_mark_and_at_a_newer_save() {
        let root = Root::connected();
        let good = server_bytes(2);
        let path = root.add_file("open.doc", &good, &good, 1, false);
        // The landing could not mark the file because a program has it open: one line, with the size and time the
        // staged copy had and the version the account has.
        let (modified_ticks, size_bytes) = poison::content_key(&path).unwrap();
        upload_finalization::note_sent_while_open(&root.db, "open.doc", &path);
        let lines = root.lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            (
                lines[0].file_id.as_str(),
                lines[0].version,
                lines[0].size_bytes,
                lines[0].modified_ticks
            ),
            ("open.doc", 1, size_bytes, modified_ticks)
        );
        assert!(lines[0].sent_at > 0);

        // The mark succeeds later: the next pass takes the line.
        assert!(placeholders::stamp_if_agreed(&root.db, "open.doc", &path).unwrap());
        upload_finalization::settle_sent_while_open(&root.db, &root.root);
        assert!(root.lines().is_empty(), "the mark took the line");

        // A newer save is staged (the account's version moved on, or an upload of the file is queued): the line goes.
        let path = root.add_file("saved-again.doc", &good, &good, 1, false);
        upload_finalization::note_sent_while_open(&root.db, "saved-again.doc", &path);
        assert_eq!(root.lines().len(), 1);
        let mut contract = root.db.get_file_contract_state("saved-again.doc").unwrap().unwrap();
        contract.current_version = 2;
        contract.local_base_version = 2;
        root.db.set_file_contract_state(&contract).unwrap();
        upload_finalization::settle_sent_while_open(&root.db, &root.root);
        assert!(root.lines().is_empty(), "a newer save took the line");
    }

    /// The landing of a new version of a file the account had already.
    #[test]
    fn a_landing_notes_a_file_a_program_has_open_and_not_one_it_marked() {
        let root = Root::connected();
        let good = server_bytes(8);
        let path = root.add_file("held.doc", &good, &good, 3, false);
        let sent = poison::content_key(&path);
        let held = std::fs::File::open(&path).unwrap();
        own_save::after_landing(&root.db, &root.root, "held.doc", true, sent);
        drop(held);
        let lines = root.lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].version, 3);
        assert_eq!(Some((lines[0].modified_ticks, lines[0].size_bytes)), sent);

        let path = root.add_file("closed.doc", &good, &good, 1, false);
        own_save::after_landing(&root.db, &root.root, "closed.doc", true, poison::content_key(&path));
        assert_eq!(placeholders::placeholder_in_sync(&path), Some(true));
        assert_eq!(root.lines().len(), 1, "a file that was marked gets no line");
    }

    /// A program that saves by replacing the file leaves an ordinary one.
    #[test]
    fn an_ordinary_file_with_zeros_at_its_end_is_emptied_too() {
        let root = Root::connected();
        let good = server_bytes(9);
        let path = root.add_file("replaced.doc", &good, &good, 1, false);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, cut_short(&good)).unwrap();
        root.note("replaced.doc", 1, &path);
        at_start(&root.db, &root.root);
        assert_eq!(root.status("replaced.doc"), FileStatus::CloudOnly);
        assert!(!placeholders::fully_on_disk(&path), "the next read fetches it whole");
        assert!(root.lines().is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_emptied_now_stays_as_it_is() {
        let root = Root::connected();
        let good = server_bytes(10);
        let path = root.add_file("busy.doc", &cut_short(&good), &good, 1, false);
        root.note("busy.doc", 1, &path);
        let held = std::fs::File::open(&path).unwrap();
        at_start(&root.db, &root.root);
        drop(held);
        assert_eq!(placeholders::placeholder_in_sync(&path), Some(false), "not marked");
        assert_eq!(root.status("busy.doc"), FileStatus::Local);
        assert_eq!(std::fs::read(&path).unwrap(), cut_short(&good));
        assert_eq!(root.lines().len(), 1, "the next start looks again");
    }

    #[test]
    fn a_file_with_another_time_is_left_alone() {
        let root = Root::connected();
        let good = server_bytes(3);
        let path = root.add_file("newer.doc", &cut_short(&good), &good, 1, false);
        let (modified_ticks, size_bytes) = poison::content_key(&path).unwrap();
        root.db
            .record_sent_while_open(&SentWhileOpen {
                file_id: "newer.doc".into(),
                version: 1,
                size_bytes,
                modified_ticks: modified_ticks - 10_000_000,
                sent_at: now_secs(),
            })
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        at_start(&root.db, &root.root);
        assert_eq!(std::fs::read(&path).unwrap(), before, "the file is not touched");
        assert_eq!(root.status("newer.doc"), FileStatus::Local);
        assert!(root.lines().is_empty(), "the line goes");
    }

    #[test]
    fn a_file_with_zeros_at_its_end_is_emptied() {
        let root = Root::connected();
        let good = server_bytes(4);
        let path = root.add_file("zeroed.doc", &cut_short(&good), &good, 1, false);
        root.note("zeroed.doc", 1, &path);
        at_start(&root.db, &root.root);
        assert_eq!(
            root.status("zeroed.doc"),
            FileStatus::CloudOnly,
            "emptied, so the next read fetches it whole"
        );
        assert!(root.lines().is_empty(), "the line goes");
    }

    #[test]
    fn a_file_that_is_the_agreed_content_stays() {
        let root = Root::connected();
        // The agreed content itself ends in zeros: it is not a cut-short file.
        let good = cut_short(&server_bytes(5));
        let path = root.add_file("agreed.doc", &good, &good, 1, false);
        root.note("agreed.doc", 1, &path);
        at_start(&root.db, &root.root);
        assert_eq!(root.status("agreed.doc"), FileStatus::Local, "its bytes are the agreed content: kept");
        assert_eq!(std::fs::read(&path).unwrap(), good);
        assert!(root.lines().is_empty());
    }

    #[test]
    fn a_file_is_emptied_only_when_the_account_has_exactly_that_version() {
        let root = Root::connected();
        let good = server_bytes(6);
        let path = root.add_file("moved-on.doc", &cut_short(&good), &good, 2, false);
        root.note("moved-on.doc", 1, &path);
        let before = std::fs::read(&path).unwrap();
        at_start(&root.db, &root.root);
        assert_eq!(root.status("moved-on.doc"), FileStatus::Local, "another version is not emptied");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(root.lines().is_empty());
    }

    #[test]
    fn a_line_of_days_ago_is_looked_at_too() {
        let root = Root::connected();
        let good = server_bytes(7);
        let path = root.add_file("old.doc", &cut_short(&good), &good, 1, false);
        let (modified_ticks, size_bytes) = poison::content_key(&path).unwrap();
        root.db
            .record_sent_while_open(&SentWhileOpen {
                file_id: "old.doc".into(),
                version: 1,
                size_bytes,
                modified_ticks,
                sent_at: now_secs() - 2 * 24 * 60 * 60,
            })
            .unwrap();
        at_start(&root.db, &root.root);
        assert!(root.lines().is_empty());
        assert_eq!(root.status("old.doc"), FileStatus::CloudOnly, "emptied, so the next read fetches it whole");
    }

    /// `id` cut short, sent while a program had it open, and still open in it while the engine starts.
    fn left_for_later(root: &Root, id: &str, good: &[u8]) -> (PathBuf, std::fs::File) {
        let path = root.add_file(id, &cut_short(good), good, 1, false);
        root.note(id, 1, &path);
        let held = std::fs::File::open(&path).unwrap();
        at_start(&root.db, &root.root);
        assert_eq!(root.lines().len(), 1, "precondition: left for later");
        (path, held)
    }

    #[test]
    fn a_file_still_in_use_is_held_and_put_right_once_it_is_let_go() {
        let root = Root::connected();
        let good = server_bytes(11);
        let (path, held) = left_for_later(&root, "held-then-right.doc", &good);
        let ask = || judge_before_sending(&root.db, &root.root, "held-then-right.doc");
        assert_eq!(ask(), Judged::NotYet("in_use"));
        assert_eq!(ask(), Judged::NotYet("in_use"), "as long as it is in use");
        assert_eq!(std::fs::read(&path).unwrap(), cut_short(&good), "not written to");
        drop(held);
        assert_eq!(ask(), Judged::PutRight { emptied: true });
        assert_eq!(root.status("held-then-right.doc"), FileStatus::CloudOnly);
        assert!(!placeholders::fully_on_disk(&path), "the next read fetches it whole");
        assert!(root.lines().is_empty());
    }

    /// A new file: its landing could not stamp it, so the next look at the journal does that first.
    #[test]
    fn a_new_file_still_in_use_is_put_right_after_its_stamp() {
        const ID: &str = "new-in-use.doc";
        let root = Root::connected();
        let good = server_bytes(17);
        let path = root.add_file(ID, &cut_short(&good), &good, 1, false);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, cut_short(&good)).unwrap();
        placeholders::convert_to_unsynced_placeholder(&path, "temporary-local-id").unwrap();
        let staged = root._temp.path().join("staged");
        std::fs::write(&staged, &good).unwrap();
        root.db
            .put_upload_finalization(&crate::state_db::UploadFinalization {
                op_id: "create".into(),
                local_file_id: "temporary-local-id".into(),
                server_file_id: ID.into(),
                target_path: ID.into(),
                payload_path: staged.to_string_lossy().into_owned(),
                stamped: false,
                review: None,
            })
            .unwrap();
        root.note(ID, 1, &path);
        let held = std::fs::File::open(&path).unwrap();
        at_start(&root.db, &root.root);
        drop(held);
        upload_finalization::retry(&root.db, &root.root);
        assert!(root.db.upload_finalizations().unwrap().is_empty(), "precondition: stamped");
        assert_eq!(
            judge_before_sending(&root.db, &root.root, ID),
            Judged::PutRight { emptied: true }
        );
    }

    #[test]
    fn a_file_changed_since_goes_up() {
        let root = Root::connected();
        let good = server_bytes(12);
        let (path, held) = left_for_later(&root, "changed-since.doc", &good);
        // Saved again by the program that still has it open.
        write_at(&path, &good[..4500], SystemTime::now() + Duration::from_secs(5));
        assert_eq!(
            judge_before_sending(&root.db, &root.root, "changed-since.doc"),
            Judged::RealChange
        );
        drop(held);
        assert!(root.lines().is_empty(), "the line goes");
        assert_eq!(std::fs::read(&path).unwrap(), &good[..4500]);
    }

    #[test]
    fn a_line_of_this_run_holds_nothing_back() {
        let root = Root::connected();
        let good = server_bytes(13);
        at_start(&root.db, &root.root);
        let path = root.add_file("this-run.doc", &cut_short(&good), &good, 1, false);
        root.note("this-run.doc", 1, &path);
        let held = std::fs::File::open(&path).unwrap();
        let ask = |id: &str| judge_before_sending(&root.db, &root.root, id);
        assert_eq!(ask("this-run.doc"), Judged::RealChange);
        drop(held);
        assert_eq!(root.lines().len(), 1, "its line stays for the next start");
        root.db.forget_sent_while_open("this-run.doc").unwrap();

        // Left by the start, and sent again since: the line is another one.
        let (path, held) = left_for_later(&root, "sent-again.doc", &good);
        root.note("sent-again.doc", 2, &path);
        assert_eq!(ask("sent-again.doc"), Judged::RealChange);
        drop(held);
        assert_eq!(root.lines().len(), 1);
    }

    #[test]
    fn a_database_that_does_not_answer_holds_the_file() {
        let root = Root::connected();
        let good = server_bytes(14);
        let (path, held) = left_for_later(&root, "no-answer.doc", &good);
        drop(held);
        let rename = |sql: &str| root.db.hold_lock_for_test().execute_batch(sql).unwrap();
        let in_two_days = now_secs() + 2 * A_DAY_SECONDS;
        rename("ALTER TABLE sent_while_open RENAME TO away");
        for now in [now_secs(), in_two_days] {
            assert_eq!(
                judge_before_sending_at(&root.db, &root.root, "no-answer.doc", now),
                Judged::NotYet("row")
            );
        }
        assert_eq!(std::fs::read(&path).unwrap(), cut_short(&good), "not written to");
        rename("ALTER TABLE away RENAME TO sent_while_open");
        assert_eq!(
            judge_before_sending(&root.db, &root.root, "no-answer.doc"),
            Judged::PutRight { emptied: true }
        );
    }

    #[test]
    fn a_file_held_for_a_day_goes_up_as_it_is() {
        let root = Root::connected();
        let good = server_bytes(15);
        let before_the_start = now_secs();
        let (path, held) = left_for_later(&root, "held-a-day.doc", &good);
        let after_the_start = now_secs();
        let ask = |now: i64| judge_before_sending_at(&root.db, &root.root, "held-a-day.doc", now);
        assert_eq!(ask(before_the_start + A_DAY_SECONDS), Judged::NotYet("in_use"));
        assert_eq!(ask(after_the_start + A_DAY_SECONDS + 1), Judged::RealChange);
        drop(held);
        assert!(root.lines().is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), cut_short(&good));
    }

    /// The scan itself: what is held is not queued and is asked again at the next pass; a change is queued.
    #[test]
    fn the_scan_queues_a_held_file_only_once_it_is_changed() {
        const ID: &str = "5e47b1c0-0000-4000-8000-000000000313";
        let root = Root::connected();
        root.db.set_sync_cursor(1).unwrap();
        root.db.full_walk_ended(true).unwrap();
        let good = server_bytes(16);
        let (path, held) = left_for_later(&root, ID, &good);
        let api = crate::api_client::ApiClient::new("http://127.0.0.1:9".into(), "token".into(), [17u8; 32]);
        let bridge =
            crate::engine_bridge::EngineBridge::new(&crate::identity::TEST, root.db.clone(), Arc::new(api));
        let mut memo = crate::watcher::ScanMemo::default();
        for pass in 1..=2 {
            crate::watcher::run_one_scan_with(&bridge, &root.root, &mut memo);
            assert!(!root.db.sync_folder_upload_queued(ID).unwrap(), "pass {pass}: held");
            assert_eq!(memo.classified, 1, "pass {pass}: looked at");
        }
        assert_eq!(root.lines().len(), 1);
        drop(held);
        write_at(&path, &good[..4500], SystemTime::now() + Duration::from_secs(5));
        crate::watcher::run_one_scan_with(&bridge, &root.root, &mut memo);
        assert!(root.db.sync_folder_upload_queued(ID).unwrap(), "the change goes up");
    }
}
