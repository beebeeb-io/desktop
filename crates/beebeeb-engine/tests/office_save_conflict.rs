//! An Office save the server refuses because someone else saved first is kept: the save stays parked with its staged
//! copy, listed with its choices, until the person answers. A running engine, its own upload path and the fake server.
//! Each scenario runs in a process of its own (the state folder is set once per process). Everything invented.

mod common;

#[cfg(not(target_os = "macos"))]
mod scenarios {
    use super::common;
    use beebeeb_engine::account::SessionGeneration;
    use beebeeb_engine::app::SyncStart;
    use beebeeb_engine::app::viewer_edit_api::{EditRefused, SaveEnd};
    use beebeeb_engine::state_db::{PendingOperation, StateDb};
    use beebeeb_engine::test_api::fake_account::{FakeAccount, account_handler};
    use beebeeb_engine::test_api::{Handler, Reply, Request};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use zeroize::Zeroizing;

    pub const ID: &str = "c2540000-0000-4000-8000-000000000002";

    /// A stored zip of word/document.xml with a comment that pads it to 6 KB.
    pub fn docx(fill: u8) -> Vec<u8> {
        let names = ["[Content_Types].xml", "word/document.xml"];
        let mut out = Vec::new();
        let mut dir = Vec::new();
        for name in names {
            let at = out.len() as u32;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&3u32.to_le_bytes());
            out.extend_from_slice(&3u32.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b"xyz");
            dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            dir.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            dir.extend_from_slice(&0u32.to_le_bytes());
            dir.extend_from_slice(&3u32.to_le_bytes());
            dir.extend_from_slice(&3u32.to_le_bytes());
            dir.extend_from_slice(&(name.len() as u16).to_le_bytes());
            dir.extend_from_slice(&[0; 8]);
            dir.extend_from_slice(&0u32.to_le_bytes());
            dir.extend_from_slice(&at.to_le_bytes());
            dir.extend_from_slice(name.as_bytes());
        }
        let dir_at = out.len() as u32;
        out.extend_from_slice(&dir);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
        out.extend_from_slice(&dir_at.to_le_bytes());
        let comment = 6 * 1024 - out.len() - 2;
        out.extend_from_slice(&(comment as u16).to_le_bytes());
        out.extend(std::iter::repeat_n(fill, comment));
        out
    }

    /// Runs `scenario` in a child process of this test binary (the state folder is set once per process).
    pub fn in_own_process(name: &str, scenario: impl FnOnce()) {
        const SCENARIO: &str = "BB_OFFICE_CONFLICT_SCENARIO";
        if std::env::var(SCENARIO).ok().as_deref() == Some(name) {
            scenario();
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([name, "--exact", "--nocapture", "--test-threads=1"])
            .env(SCENARIO, name)
            .output()
            .expect("the scenario's own process");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "{name}, in its own process ({}):\n--- stdout\n{stdout}\n--- stderr\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// The document's row with the version a download gets, as the server names it once a newer one was saved: the
    /// app learns from it which version refused its save.
    fn with_download_version(account: &FakeAccount, reply: Reply) -> Reply {
        let mut row: serde_json::Value = serde_json::from_slice(&reply.body).expect("a row");
        let (Some(frames), Some(object)) = (account.stored_frames(ID), row["current_object_version_id"].as_str()) else {
            return reply;
        };
        // As the server builds it: from the stored chunks alone, each 28 bytes (nonce and tag) over its content.
        let sizes: Vec<usize> = frames.iter().map(Vec::len).collect();
        let wire: usize = sizes.iter().sum();
        row["download_version"] = serde_json::json!({
            "object_version_id": object,
            "version_number": row["version_number"],
            "chunk_count": sizes.len(),
            "chunk_size_bytes": sizes[0] - 28,
            "plaintext_size_bytes": wire - 28 * sizes.len(),
            "ciphertext_size_bytes": wire,
            "chunks": sizes
                .iter()
                .enumerate()
                .map(|(index, size)| serde_json::json!({ "index": index, "size_bytes": size }))
                .collect::<Vec<_>>(),
        });
        Reply::ok(row)
    }

    /// A running, synced engine with the document at version 1. `hold`: the upload's init waits while it is set.
    pub fn start() -> (common::Setup, Arc<AtomicBool>) {
        let hold = Arc::new(AtomicBool::new(false));
        let held = hold.clone();
        let s = common::setup_with_account(move |account, _, _| -> Handler {
            let inner = account_handler(account.clone());
            Arc::new(move |req: &Request| {
                if req.method == "GET" && req.path == format!("/api/v1/files/{ID}") {
                    return with_download_version(&account, inner(req));
                }
                if req.method == "POST" && req.path.starts_with("/api/v1/uploads/init") {
                    let until = Instant::now() + Duration::from_secs(30);
                    while held.load(Ordering::SeqCst) && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
                inner(req)
            })
        });
        s.account
            .add_file_with_content(ID, None, "Beebeeb editor test.docx", &docx(b'a'));
        s.sign_in();
        s.unlock();
        let folder = s.home.join("Beebeeb Test");
        assert_eq!(s.engine.start_sync(folder.clone()), Ok(SyncStart::Started));
        s.engine.use_sync_root_for_test(folder);
        assert!(common::wait_for_rows(&s.state_db(), 8) >= 8);
        // Let the first tick settle, as it has by the time a person has typed.
        std::thread::sleep(Duration::from_secs(3));
        (s, hold)
    }

    pub fn db(s: &common::Setup) -> StateDb {
        StateDb::open(s.state_db()).expect("the state opens")
    }

    pub fn ops(s: &common::Setup, id: &str) -> Vec<PendingOperation> {
        db(s).list_operations_for_file(id).unwrap()
    }

    /// The window's opening of the document, as `begin` makes it.
    pub fn open(s: &common::Setup) -> (SessionGeneration, u64) {
        let session = s.engine.session_turn();
        (session, s.engine.viewer_opening(session, ID))
    }

    pub fn save_in(
        s: &common::Setup,
        (session, opening): (SessionGeneration, u64),
        bytes: &[u8],
        base: i64,
    ) -> Result<SaveEnd, EditRefused> {
        let bytes = Zeroizing::new(bytes.to_vec());
        s.engine.save_office_for(session, ID, &bytes, base, opening)
    }

    /// Saves each of `saved` from version 1 while the upload is held, another device saves version 2 meanwhile, then
    /// the server answers. Returns once this PC knows version 2 and the queue has settled.
    pub fn refused(s: &common::Setup, hold: &AtomicBool, window: (SessionGeneration, u64), saved: &[&[u8]]) {
        hold.store(true, Ordering::SeqCst);
        for bytes in saved {
            assert_eq!(save_in(s, window, bytes, 1), Ok(SaveEnd::Uploading { base: 1 }));
        }
        s.account.push_newer_version(ID, &docx(b'z')).expect("another device saves");
        hold.store(false, Ordering::SeqCst);
        let known = common::wait_until(60, || {
            let db = db(s);
            let version = db.get_file_contract_state(ID).unwrap().map(|c| c.current_version);
            version == Some(2)
                && db
                    .list_operations_for_file(ID)
                    .unwrap()
                    .iter()
                    .all(|op| op.attempts >= op.max_attempts)
        });
        assert!(known, "the refusal did not settle");
        // The background watcher looks every 100 ms: it has had its say after this.
        std::thread::sleep(Duration::from_secs(4));
    }

    /// The parked save: one op, its staged copy still `bytes`, listed with the choices, also in a fresh state handle.
    pub fn assert_parked(s: &common::Setup, bytes: &[u8]) {
        let queued = ops(s, ID);
        assert_eq!(queued.len(), 1, "the refused save stays queued");
        assert_eq!(queued[0].last_error.as_deref(), Some("stale_base"));
        let staged = queued[0].payload_path.clone().expect("a staged copy");
        assert_eq!(std::fs::read(staged).expect("the staged copy is readable"), bytes);
        let listed = db(s).unsent_changes(0, 10, 0).unwrap();
        assert_eq!(listed.total, 1);
        assert_eq!(format!("{:?}", listed.items[0].exits), "[KeepBoth, KeepOther, KeepThisPcs]");
    }

    /// The server's own bytes of `id` now.
    pub fn server_bytes(s: &common::Setup, id: &str) -> Vec<u8> {
        let cancel = AtomicBool::new(false);
        let opened = s.engine.open_file_in_memory(id, 1 << 26, &|_, _| {}, &cancel);
        opened.expect("the file downloads").bytes.to_vec()
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_refused_save_stays_parked_with_its_copy_and_its_choices() {
    use scenarios::*;
    in_own_process("a_refused_save_stays_parked_with_its_copy_and_its_choices", || {
        let (s, hold) = start();
        let window = open(&s);
        let mine = docx(b'b');
        refused(&s, &hold, window, &[&mine]);
        assert_parked(&s, &mine);
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn two_saves_before_the_refusal_keep_the_newest_bytes() {
    use scenarios::*;
    in_own_process("two_saves_before_the_refusal_keep_the_newest_bytes", || {
        let (s, hold) = start();
        let window = open(&s);
        let (first, second) = (docx(b'b'), docx(b'c'));
        refused(&s, &hold, window, &[&first, &second]);
        assert_parked(&s, &second);
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn keep_mine_leaves_the_new_version_and_nothing_parked() {
    use beebeeb_engine::app::viewer_edit_api::SaveEnd;
    use scenarios::*;
    in_own_process("keep_mine_leaves_the_new_version_and_nothing_parked", || {
        let (s, hold) = start();
        let window = open(&s);
        refused(&s, &hold, window, &[&docx(b'b')]);
        let typed = docx(b'd');
        assert_eq!(save_in(&s, window, &typed, 2), Ok(SaveEnd::Uploading { base: 2 }));
        assert!(
            common::wait_until(60, || s.account.item_state(ID).map(|state| state.0) == Some(3)),
            "mine did not land"
        );
        std::thread::sleep(std::time::Duration::from_secs(2));
        assert_eq!(ops(&s, ID).len(), 0, "nothing stays parked beside the answer");
        assert_eq!(db(&s).unsent_changes(0, 10, 0).unwrap().total, 0);
        assert_eq!(server_bytes(&s, ID), typed);
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn keep_both_leaves_the_new_file_and_nothing_parked() {
    use scenarios::*;
    in_own_process("keep_both_leaves_the_new_file_and_nothing_parked", || {
        let (s, hold) = start();
        let window = open(&s);
        let mine = docx(b'b');
        refused(&s, &hold, window, &[&mine]);
        let bytes = zeroize::Zeroizing::new(mine.clone());
        let copy = s
            .engine
            .save_office_copy_for(window.0, ID, &bytes, "Invented PC", "10.15", window.1)
            .expect("the copy is stored");
        assert!(
            common::wait_until(60, || s.account.item_state(&copy.id).is_some() && ops(&s, &copy.id).is_empty()),
            "the copy did not land"
        );
        assert_eq!(ops(&s, ID).len(), 0, "nothing stays parked beside the copy");
        assert_eq!(db(&s).unsent_changes(0, 10, 0).unwrap().total, 0);
        assert_eq!(server_bytes(&s, ID), docx(b'z'), "the other device's version is the file");
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn keep_theirs_leaves_nothing_and_shows_theirs() {
    use beebeeb_engine::app::viewer_api::LocalCopy;
    use scenarios::*;
    in_own_process("keep_theirs_leaves_nothing_and_shows_theirs", || {
        let (s, hold) = start();
        let window = open(&s);
        let mine = docx(b'b');
        refused(&s, &hold, window, &[&mine]);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let shown = || match s.engine.open_local_copy_in_memory(ID, 1 << 26, &cancel) {
            Ok(LocalCopy::Opened(copy)) => Some(copy.bytes.to_vec()),
            _ => None,
        };
        assert_ne!(shown().as_deref(), Some(mine.as_slice()), "the parked copy is not the file");
        // The window's order: the new opening first, then the earlier one's edit is dropped.
        let reopened = open(&s);
        let asked = [ops(&s, ID)[0].op_id.clone()];
        s.engine.viewer_discard_saves(reopened.0, ID, window.1, &asked).unwrap();
        assert_eq!(ops(&s, ID).len(), 0);
        assert_eq!(db(&s).unsent_changes(0, 10, 0).unwrap().total, 0);
        assert_ne!(shown().as_deref(), Some(mine.as_slice()), "what was dropped is never read as theirs");
        assert_eq!(server_bytes(&s, ID), docx(b'z'));
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn mine_after_a_lock_and_unlock_leaves_nothing_parked() {
    use beebeeb_engine::app::viewer_edit_api::SaveEnd;
    use scenarios::*;
    in_own_process("mine_after_a_lock_and_unlock_leaves_nothing_parked", || {
        let (s, hold) = start();
        let window = open(&s);
        let mine = docx(b'b');
        refused(&s, &hold, window, &[&mine]);
        s.engine.lock_screen().expect("the screen locks");
        assert_parked(&s, &mine);
        s.engine
            .unlock_screen_platform_verified(s.engine.session_turn())
            .expect("the screen opens");
        let after = open(&s);
        s.engine.viewer_opening_continues(ID, window.1, after.1);
        let typed = docx(b'd');
        assert_eq!(save_in(&s, after, &typed, 2), Ok(SaveEnd::Uploading { base: 2 }));
        assert!(
            common::wait_until(60, || s.account.item_state(ID).map(|state| state.0) == Some(3)),
            "mine did not land"
        );
        // The server has the version before this app has settled its queue.
        assert!(common::wait_until(20, || ops(&s, ID).is_empty()), "{} left in the queue", ops(&s, ID).len());
        assert_eq!(server_bytes(&s, ID), typed);
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_save_being_sent_at_the_answer_is_retired_once_the_answer_landed() {
    use beebeeb_engine::app::viewer_edit_api::SaveEnd;
    use scenarios::*;
    use std::sync::atomic::Ordering;
    in_own_process("a_save_being_sent_at_the_answer_is_retired_once_the_answer_landed", || {
        let (s, hold) = start();
        let window = open(&s);
        refused(&s, &hold, window, &[&docx(b'b')]);
        let first = ops(&s, ID)[0].op_id.clone();
        db(&s)
            .test_execute(&format!("UPDATE operation_queue SET claim_id = 'c1' WHERE op_id = '{first}'"))
            .unwrap();
        hold.store(true, Ordering::SeqCst);
        let typed = docx(b'd');
        assert_eq!(save_in(&s, window, &typed, 2), Ok(SaveEnd::Uploading { base: 2 }));
        assert_eq!(ops(&s, ID).len(), 2, "the one being sent is left alone");
        db(&s)
            .test_execute(&format!("UPDATE operation_queue SET claim_id = NULL WHERE op_id = '{first}'"))
            .unwrap();
        hold.store(false, Ordering::SeqCst);
        assert!(common::wait_until(60, || ops(&s, ID).is_empty()), "the earlier save stayed");
        assert_eq!(server_bytes(&s, ID), typed);
    });
}

/// The scenarios need the test build, which does not start on macOS: here only that refusal is tested.
#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
