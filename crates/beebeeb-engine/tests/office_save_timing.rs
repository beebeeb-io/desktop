//! Where an Office save's time goes, and what a save is (desktop mac-247, mac-254): a 6 KB docx of the fake account,
//! kept on this PC by a running engine, saved through the engine's own upload path against the fake server.
//!
//! A save answers once the change is durable on this PC (the op queued, the staged blob kept): in under a second,
//! whatever the server does. The upload goes on in the background. Four scenarios, each in a process of its own (the
//! state folder is set once per process):
//! 1. the upload is held back by the server: the save answers at once with the op queued; released, it lands as
//!    version 2, the queue is empty, the next open reads the saved bytes;
//! 2. the server answers 409 (the file moved on): the file's newer version is taken in, it is not this opening's own
//!    (the viewer is asked), and a save from the old base answers Conflict;
//! 3. the engine stops before the landing: the op and its staged blob are still in the state database;
//! 4. three saves in a row, each answering in under a second.
//!
//! The recovery draft is the host's: `edit_window_tests.rs`. Everything invented.

mod common;

#[cfg(not(target_os = "macos"))]
use std::sync::atomic::Ordering;

#[cfg(not(target_os = "macos"))]
mod scenarios {
    use super::common;
    use beebeeb_engine::app::SyncStart;
    use beebeeb_engine::app::viewer_api::LocalCopy;
    use beebeeb_engine::app::viewer_edit_api::SaveEnd;
    use beebeeb_engine::state_db::StateDb;
    use beebeeb_engine::test_api::{Handler, Reply, Request};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use zeroize::Zeroizing;

    pub const ID: &str = "c2540000-0000-4000-8000-000000000001";

    // A stored zip of word/document.xml with a comment that pads it to 6 KB.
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
        const SCENARIO: &str = "BB_OFFICE_SAVE_SCENARIO";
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

    /// The fake's switches: the upload's init waits while `hold` is set (at most 30 s); `stale` makes it answer 409
    /// and the file's head read name version 2 (another device saved first).
    pub struct Switches {
        pub hold: Arc<AtomicBool>,
        pub stale: Arc<AtomicBool>,
    }

    pub fn start(hold_first: bool) -> (common::Setup, Switches) {
        let switches = Switches {
            hold: Arc::new(AtomicBool::new(hold_first)),
            stale: Arc::new(AtomicBool::new(false)),
        };
        let (hold, stale) = (switches.hold.clone(), switches.stale.clone());
        let s = common::setup_with(move |inner, _, _| -> Handler {
            Arc::new(move |req: &Request| {
                let init = req.method == "POST" && req.path.starts_with("/api/v1/uploads/init");
                if init {
                    let until = Instant::now() + Duration::from_secs(30);
                    while hold.load(Ordering::SeqCst) && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if stale.load(Ordering::SeqCst) {
                        return Reply::json(409, serde_json::json!({ "error": beebeeb_engine::api_client::STALE_BASE_MESSAGE }));
                    }
                }
                let mut reply = inner(req);
                let head = req.method == "GET"
                    && req.path.starts_with("/api/v1/files/")
                    && !req.path.contains('?')
                    && !req.path.contains("/chunks/")
                    && !req.path.ends_with("/versions");
                if head
                    && stale.load(Ordering::SeqCst)
                    && reply.status == 200
                    && let Ok(mut node) = serde_json::from_slice::<serde_json::Value>(&reply.body)
                {
                    node["download_version"]["version_number"] = serde_json::json!(2);
                    reply.body = node.to_string().into_bytes();
                }
                reply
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
        (s, switches)
    }

    pub fn ops(s: &common::Setup) -> usize {
        StateDb::open(s.state_db()).unwrap().list_operations_for_file(ID).unwrap().len()
    }

    /// One save from `base`: its answer and how long it took.
    pub fn save(s: &common::Setup, bytes: &[u8], base: i64) -> (Result<SaveEnd, beebeeb_engine::app::viewer_edit_api::EditRefused>, u128) {
        let session = s.engine.session_turn();
        let opening = s.engine.viewer_opening(session, ID);
        save_in(s, session, opening, bytes, base)
    }

    pub fn save_in(
        s: &common::Setup,
        session: beebeeb_engine::account::SessionGeneration,
        opening: u64,
        bytes: &[u8],
        base: i64,
    ) -> (Result<SaveEnd, beebeeb_engine::app::viewer_edit_api::EditRefused>, u128) {
        let bytes = Zeroizing::new(bytes.to_vec());
        let began = Instant::now();
        let end = s.engine.save_office_for(session, ID, &bytes, base, opening);
        (end, began.elapsed().as_millis())
    }

    pub fn local_copy_is(s: &common::Setup, want: &[u8]) -> bool {
        let cancel = AtomicBool::new(false);
        matches!(
            s.engine.open_local_copy_in_memory(ID, 1 << 26, &cancel),
            Ok(LocalCopy::Opened(copy)) if copy.bytes.as_slice() == want
        )
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_held_upload_does_not_hold_the_save_and_lands_later_as_the_next_version() {
    use scenarios::*;
    in_own_process("a_held_upload_does_not_hold_the_save_and_lands_later_as_the_next_version", || {
        let (s, switches) = start(true);
        let session = s.engine.session_turn();
        let opening = s.engine.viewer_opening(session, ID);
        let bytes = docx(b'b');
        let (end, ms) = save_in(&s, session, opening, &bytes, 1);
        eprintln!("office save test: local_ms={ms} end={end:?}");
        assert_eq!(end.ok(), Some(beebeeb_engine::app::viewer_edit_api::SaveEnd::Uploading { base: 1 }));
        assert!(ms <= 1000, "the save took {ms} ms with the upload held back");
        assert_eq!(ops(&s), 1, "the op is queued while the upload is held");
        // Released: it lands as version 2, the op leaves the queue, the viewer's own version is 2.
        switches.hold.store(false, Ordering::SeqCst);
        assert!(common::wait_until(30, || ops(&s) == 0), "the upload did not land");
        assert!(
            common::wait_until(10, || s
                .engine
                .edit_facts_for(session, ID, opening)
                .is_ok_and(|facts| facts.version == 2 && facts.own)),
            "version 2 is not this opening's own"
        );
        assert!(common::wait_until(10, || local_copy_is(&s, &bytes)), "the next open does not read the saved bytes");
        s.engine.stop();
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_refused_upload_asks_the_viewer_and_a_save_from_the_old_base_is_a_conflict() {
    use beebeeb_engine::app::viewer_edit_api::SaveEnd;
    use scenarios::*;
    in_own_process("a_refused_upload_asks_the_viewer_and_a_save_from_the_old_base_is_a_conflict", || {
        let (s, switches) = start(false);
        switches.stale.store(true, Ordering::SeqCst);
        let session = s.engine.session_turn();
        let opening = s.engine.viewer_opening(session, ID);
        let (end, ms) = save_in(&s, session, opening, &docx(b'c'), 1);
        assert_eq!(end.ok(), Some(SaveEnd::Uploading { base: 1 }));
        assert!(ms <= 1000, "the save took {ms} ms");
        // The server's newer version is taken in, and it is not this opening's own: the viewer asks.
        assert!(
            common::wait_until(30, || s
                .engine
                .edit_facts_for(session, ID, opening)
                .is_ok_and(|facts| facts.version == 2 && !facts.own)),
            "the newer version was not announced"
        );
        let (again, _) = save_in(&s, session, opening, &docx(b'd'), 1);
        assert_eq!(again.ok(), Some(SaveEnd::Conflict { theirs: 2, refused: None }));
        s.engine.stop();
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn an_engine_stopped_before_the_landing_keeps_the_op_and_its_staged_blob() {
    use scenarios::*;
    in_own_process("an_engine_stopped_before_the_landing_keeps_the_op_and_its_staged_blob", || {
        let (s, switches) = start(true);
        let (end, _) = save(&s, &docx(b'e'), 1);
        assert_eq!(end.ok(), Some(beebeeb_engine::app::viewer_edit_api::SaveEnd::Uploading { base: 1 }));
        s.engine.stop();
        // What the next start finds: read through a database handle of its own.
        let db = beebeeb_engine::state_db::StateDb::open(s.state_db()).unwrap();
        let queued = db.list_operations_for_file(ID).unwrap();
        assert_eq!(queued.len(), 1, "the op is kept");
        let staged = queued[0].payload_path.clone().expect("the staged blob is named");
        assert!(std::path::Path::new(&staged).is_file(), "the staged blob is kept");
        assert!(db.held_write(ID).unwrap().is_some(), "the file's write is kept");
        switches.hold.store(false, Ordering::SeqCst);
    });
}

#[cfg(not(target_os = "macos"))]
#[test]
fn three_saves_in_a_row_each_answer_in_under_a_second_and_each_lands() {
    use beebeeb_engine::app::viewer_edit_api::SaveEnd;
    use scenarios::*;
    in_own_process("three_saves_in_a_row_each_answer_in_under_a_second_and_each_lands", || {
        let (s, _switches) = start(false);
        let session = s.engine.session_turn();
        let opening = s.engine.viewer_opening(session, ID);
        let mut last = Vec::new();
        for round in 0..3u8 {
            let bytes = docx(b'b' + round);
            let base = i64::from(round) + 1;
            // As the window does: the next save is from the version the last one became, once it landed.
            assert!(
                common::wait_until(30, || s
                    .engine
                    .edit_facts_for(session, ID, opening)
                    .is_ok_and(|facts| facts.version == base)),
                "round {round}: the file is not at version {base}"
            );
            let (end, ms) = save_in(&s, session, opening, &bytes, base);
            eprintln!("office save test: round={round} local_ms={ms} end={end:?}");
            assert_eq!(end.ok(), Some(SaveEnd::Uploading { base }));
            assert!(ms <= 1000, "save {round} took {ms} ms");
            last = bytes;
        }
        assert!(common::wait_until(30, || local_copy_is(&s, &last)), "the next open does not read the last save");
        s.engine.stop();
    });
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
