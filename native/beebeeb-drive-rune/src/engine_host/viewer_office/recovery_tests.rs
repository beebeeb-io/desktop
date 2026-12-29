//! Data tests of the recovery store's door and of the editor's words (`frames/office/edit/recovery.rs`).

use std::collections::BTreeMap;
use std::sync::Mutex;

use super::*;
use crate::frames::office::edit::{EditUi, recovery as words};

const FILE: &str = "00000000-0000-4000-8000-000000000001";
const OTHER: &str = "00000000-0000-4000-8000-000000000002";

/// A fake engine store: blobs by file id as (time, base, bytes), for one session.
#[derive(Default)]
struct Fake {
    blobs: Mutex<BlobMap>,
    turn: u64,
}

impl Blobs for Fake {
    fn put(
        &self,
        session: SessionGeneration,
        id: &str,
        base: i64,
        bytes: &Zeroizing<Vec<u8>>,
    ) -> Result<(), RecoveryRefused> {
        if session != SessionGeneration::for_test(self.turn) {
            return Err(RecoveryRefused::NotSignedIn);
        }
        // 14:32:07 UTC on a day.
        let at = 86_400 * 100 + 14 * 3600 + 32 * 60 + 7;
        self.blobs
            .lock()
            .unwrap()
            .insert(id.to_string(), (at, base, bytes.to_vec()));
        Ok(())
    }
    fn list(&self, session: SessionGeneration) -> Result<Vec<RecoveryEntry>, RecoveryRefused> {
        if session != SessionGeneration::for_test(self.turn) {
            return Err(RecoveryRefused::NotSignedIn);
        }
        Ok(self
            .blobs
            .lock()
            .unwrap()
            .iter()
            .map(|(id, (at, base, _))| RecoveryEntry {
                file_id: id.clone(),
                saved_at: *at,
                base: *base,
            })
            .collect())
    }
    fn take(&self, _session: SessionGeneration, id: &str) -> Result<Zeroizing<Vec<u8>>, RecoveryRefused> {
        self.blobs
            .lock()
            .unwrap()
            .get(id)
            .map(|b| Zeroizing::new(b.2.clone()))
            .ok_or(RecoveryRefused::NotFound)
    }
    fn discard(&self, _session: SessionGeneration, id: &str) -> Result<(), RecoveryRefused> {
        self.blobs
            .lock()
            .unwrap()
            .remove(id)
            .map(|_| ())
            .ok_or(RecoveryRefused::NotFound)
    }
}

fn store() -> (Arc<Fake>, Recovery) {
    let fake = Arc::new(Fake::default());
    (fake.clone(), Recovery::new(fake, SessionGeneration::for_test(0)))
}

fn bytes(text: &str) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(text.as_bytes().to_vec())
}

#[test]
fn recovery_restore_after_helper_kill_is_the_snapshots_text() {
    let (_fake, recovery) = store();
    assert!(recovery.keep(FILE, 3, &bytes("snapshot at 14:32:07")));
    // A newer snapshot replaces the older one; the helper then dies and the restore is the last snapshot's.
    assert!(recovery.keep(FILE, 3, &bytes("snapshot later")));
    assert_eq!(&**recovery.restore(FILE).unwrap(), b"snapshot later");
}

#[test]
fn recovery_restore_after_app_restart_opens_the_snapshots_bytes() {
    let (fake, first) = store();
    first.keep(FILE, 1, &bytes("kept text"));
    drop(first);
    // A new app run: a new store over the same blobs.
    let second = Recovery::new(fake, SessionGeneration::for_test(0));
    assert_eq!(second.offer(FILE).unwrap().at, local_1432());
    assert_eq!(&**second.restore(FILE).unwrap(), b"kept text");
    // The blob stays after a restore (a crash right after loses nothing).
    assert!(second.offer(FILE).is_some());
}

#[test]
fn recovery_discard_deletes_the_blob() {
    let (_fake, recovery) = store();
    recovery.keep(FILE, 1, &bytes("x"));
    recovery.discard(FILE);
    assert!(recovery.offer(FILE).is_none());
    assert!(recovery.restore(FILE).is_none());
}

#[test]
fn recovery_a_save_deletes_the_blob_and_only_that_files() {
    let (_fake, recovery) = store();
    recovery.keep(FILE, 1, &bytes("x"));
    recovery.keep(OTHER, 1, &bytes("y"));
    recovery.saved(FILE);
    assert!(recovery.offer(FILE).is_none());
    assert!(recovery.offer(OTHER).is_some());
}

#[test]
fn recovery_another_session_keeps_and_lists_nothing() {
    let (fake, _) = store();
    let stale = Recovery::new(fake, SessionGeneration::for_test(1));
    assert!(!stale.keep(FILE, 1, &bytes("x")));
    assert!(stale.pending().is_empty());
    assert!(stale.offer(FILE).is_none());
}

/// The blob's 14:32:07 UTC, on this PC's clock.
fn local_1432() -> String {
    chrono::DateTime::<chrono::Local>::from(
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(86_400 * 100 + 14 * 3600 + 32 * 60 + 7),
    )
    .format("%H:%M")
    .to_string()
}

#[test]
fn recovery_pending_lists_the_accounts_blobs_for_the_notice() {
    let (_fake, recovery) = store();
    assert_eq!(words::unlocked_words(recovery.pending().len(), None), None);
    recovery.keep(FILE, 1, &bytes("x"));
    recovery.keep(OTHER, 1, &bytes("y"));
    let pending = recovery.pending();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|p| p.at == local_1432()));
    assert_eq!(
        words::unlocked_words(2, None).unwrap(),
        concat!(
            "Unsaved changes to 2 files were kept on ",
            beebeeb_engine::device_word!(),
            "."
        )
    );
}

#[test]
fn recovery_words_follow_the_editor_state() {
    let mut edit = EditUi::new(beebeeb_office_protocol::office::EditKind::Docx);
    assert_eq!(words::banner(Some(&edit), None), None);
    let offer = RecoveryOffer {
        at: "14:32".to_string(),
    };
    assert_eq!(
        words::banner(Some(&edit), Some(&offer)),
        Some(words::Banner::Offer {
            at: "14:32".to_string()
        })
    );
    assert_eq!(
        words::offer_words("Plan.docx", "14:32"),
        "Unsaved changes to Plan.docx from 14:32."
    );
    edit.restored = Some("14:32".to_string());
    let restored = words::banner(Some(&edit), Some(&offer)).unwrap();
    assert!(
        words::words(&restored, "Plan.docx").starts_with("The editor stopped. Your changes up to 14:32 are restored.")
    );
    // Two crashes: read-only, with the restored copy as the Keep both path.
    edit.stopped = true;
    let read_only = words::banner(Some(&edit), None).unwrap();
    assert!(matches!(read_only, words::Banner::ReadOnly { at: Some(_) }));
    assert!(words::words(&read_only, "Plan.docx").contains("read-only"));
}

/// v3 bug 3: the notice's time is this PC's clock, not UTC.
#[test]
fn recovery_times_are_shown_in_the_local_zone() {
    use std::time::{Duration, UNIX_EPOCH};
    let zone = chrono::FixedOffset::east_opt(2 * 3600).unwrap();
    let at = UNIX_EPOCH + Duration::from_secs(86_400 * 100 + 14 * 3600 + 32 * 60 + 7);
    assert_eq!(super::super::clock_in(at, &zone), "16:32");
}

/// v3 bug 4: after the person's own Restore no editor stopped, and the bar must not say so.
#[test]
fn restore_by_the_person_does_not_say_the_editor_stopped() {
    let mut edit = EditUi::new(beebeeb_office_protocol::office::EditKind::Docx);
    edit.restored = Some("14:32".to_string());
    edit.restored_by_you = true;
    let banner = words::banner(Some(&edit), None).unwrap();
    let said = words::words(&banner, "Plan.docx");
    assert!(!said.contains("stopped"), "{said}");
    assert!(said.contains("14:32") && said.contains("restored"), "{said}");
}

/// The blobs by file id: `(saved_at, session, bytes)`.
type BlobMap = BTreeMap<String, (i64, i64, Vec<u8>)>;

#[test]
fn tap_type_undo_to_saved_drops_the_draft() {
    let (fake, recovery) = store();
    let mut tap = Tap::new(recovery, FILE, 1);
    tap.edited(5);
    tap.keep(&bytes("typed"));
    assert!(fake.blobs.lock().unwrap().contains_key(FILE));
    tap.edited(0);
    assert!(
        fake.blobs.lock().unwrap().is_empty(),
        "back at the saved content: no draft"
    );
    tap.keep(&bytes("late snapshot of an earlier state"));
    assert!(fake.blobs.lock().unwrap().is_empty());
}

/// What was set aside for the other version is not the session's to drop any more; the person's own Discard still is.
#[test]
fn tap_what_was_set_aside_goes_only_with_a_discard() {
    let (fake, recovery) = store();
    let mut tap = Tap::new(recovery, FILE, 4);
    tap.edited(5);
    tap.keep(&bytes("an older snapshot"));
    let aside = tap.aside();
    assert!(aside(&bytes("the whole document")));
    tap.edited(0);
    tap.closing();
    {
        let blobs = fake.blobs.lock().unwrap();
        let (_, base, kept) = blobs.get(FILE).expect("still kept");
        assert_eq!((*base, kept.as_slice()), (4, b"the whole document".as_slice()));
    }
    tap.discarded();
    assert!(fake.blobs.lock().unwrap().is_empty());
}

#[test]
fn tap_close_clean_drops_and_close_unsaved_keeps() {
    let (fake, recovery) = store();
    let mut tap = Tap::new(recovery, FILE, 1);
    tap.edited(5);
    tap.keep(&bytes("typed"));
    tap.closing();
    assert!(
        fake.blobs.lock().unwrap().contains_key(FILE),
        "unsaved: the draft stays"
    );
    // A save of content 5 is handed over: the draft is the saved document.
    tap.saved(5);
    assert!(fake.blobs.lock().unwrap().is_empty());
}

#[test]
fn tap_a_save_not_confirmed_keeps_the_draft_and_a_queued_one_leaves_it_to_the_landing() {
    let (fake, recovery) = store();
    let mut tap = Tap::new(recovery, FILE, 1);
    tap.edited(5);
    tap.keep(&bytes("typed"));
    // The bytes were handed over and the server answered Conflict: no call reaches the Tap, the draft stays.
    assert!(tap.unsaved());
    tap.closing();
    assert!(fake.blobs.lock().unwrap().contains_key(FILE), "a failed save keeps the draft");
    // Stored on this PC: nothing unsaved, but the draft stays until the upload lands (not the Tap's to drop).
    tap.queued(5);
    assert!(!tap.unsaved());
    tap.closing();
    tap.edited(5);
    assert!(fake.blobs.lock().unwrap().contains_key(FILE), "queued: the landing check drops it");
}

/// The door a lock and a quit seal through is made once, as the editor starts: after a save the drafts it writes name the
/// new version, and no content id (content 0 is the document as it was opened, which the new version is not).
#[test]
fn after_a_save_a_draft_names_the_new_version_and_no_content_id() {
    let (fake, recovery) = store();
    let mut tap = Tap::new(recovery, FILE, 1);
    let sink = tap.sink();
    let kept = || {
        let (_, base, plain) = fake.blobs.lock().unwrap().get(FILE).cloned().expect("a draft");
        let plain = Zeroizing::new(plain);
        let (content, package) = split_content_id(&plain);
        (base, content, package.to_vec())
    };
    assert!(sink(&bytes("typed"), Some(3)));
    assert_eq!(kept(), (1, Some(3), b"typed".to_vec()));
    tap.saved(3);
    assert!(tap.based_on(2, None), "another version than before");
    assert!(!tap.based_on(2, None), "the same one");
    assert!(sink(&bytes("all undone"), Some(0)));
    assert_eq!(kept(), (2, None, b"all undone".to_vec()));
}

/// What is typed after a save that still waits names that save, and no longer once it became a version.
#[test]
fn a_draft_names_the_save_it_was_typed_after_until_that_save_is_a_version() {
    use beebeeb_engine::app::office_recovery::split_after;
    let (fake, recovery) = store();
    let mut tap = Tap::new(recovery, FILE, 1);
    let sink = tap.sink();
    let after = || {
        let (_, base, plain) = fake.blobs.lock().unwrap().get(FILE).cloned().expect("a draft");
        (base, split_after(&plain).0.map(str::to_string))
    };
    assert!(tap.based_on(1, Some("w".into())), "another save than before");
    assert!(!tap.based_on(1, Some("w".into())), "the same one");
    assert!(sink(&bytes("typed"), Some(3)));
    assert_eq!(after(), (1, Some("w".into())));
    let reader = Recovery::new(fake.clone(), SessionGeneration::for_test(0));
    let (write, package) = reader.open_kept(FILE).expect("the draft");
    assert_eq!((write.as_deref(), package.as_slice()), (Some("w"), &b"typed"[..]));
    assert!(tap.based_on(2, None));
    assert!(sink(&bytes("typed on"), Some(4)));
    assert_eq!(after(), (2, None));
}

/// An older draft (a crash's) is the person's to Restore or Discard: the first caret move (content 0 again), closing
/// the editor and a late snapshot of the saved content do not delete it. Only Discard does.
#[test]
fn tap_a_pending_older_draft_stays_until_restore_or_discard() {
    let (fake, recovery) = store();
    recovery.keep(FILE, 1, &bytes("older crash"));
    let mut tap = Tap::new(recovery, FILE, 1);
    tap.edited(0);
    tap.closing();
    assert!(
        fake.blobs.lock().unwrap().contains_key(FILE),
        "a caret move at the saved content keeps the older draft"
    );
    tap.discarded();
    assert!(fake.blobs.lock().unwrap().is_empty(), "Discard deletes it");
}

// ---------------------------------------------------------------------------------------------------------------
// mac-268: a Discard is final. The draft goes after every writer of it is muted, and a late write is a no-op.
// ---------------------------------------------------------------------------------------------------------------

/// A store whose write waits for a signal while it is inside, as the engine's does while it seals and syncs the blob:
/// the write of a snapshot or of the flush on another thread, half done when a Discard comes.
struct Slow {
    inner: Fake,
    entered: std::sync::mpsc::Sender<()>,
    go: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Blobs for Slow {
    fn put(
        &self,
        session: SessionGeneration,
        id: &str,
        base: i64,
        bytes: &Zeroizing<Vec<u8>>,
    ) -> Result<(), RecoveryRefused> {
        let _ = self.entered.send(());
        let _ = self.go.lock().unwrap().recv();
        self.inner.put(session, id, base, bytes)
    }
    fn list(&self, session: SessionGeneration) -> Result<Vec<RecoveryEntry>, RecoveryRefused> {
        self.inner.list(session)
    }
    fn take(&self, session: SessionGeneration, id: &str) -> Result<Zeroizing<Vec<u8>>, RecoveryRefused> {
        self.inner.take(session, id)
    }
    fn discard(&self, session: SessionGeneration, id: &str) -> Result<(), RecoveryRefused> {
        self.inner.discard(session, id)
    }
}

/// The flush a lock or a quit asks for writes on the host's thread. A Discard that comes while that write is half done
/// must wait for it and delete what it wrote: muting first and deleting after (not the reverse, and not a flag read
/// before the write and written after it).
#[test]
fn tap_a_write_in_progress_when_discard_comes_is_deleted_by_it() {
    let (entered, entered_at) = std::sync::mpsc::channel();
    let (go, go_at) = std::sync::mpsc::channel();
    let slow = Arc::new(Slow {
        inner: Fake::default(),
        entered,
        go: Mutex::new(go_at),
    });
    let tap = Tap::new(Recovery::new(slow.clone(), SessionGeneration::for_test(0)), FILE, 1);
    let sink = tap.sink();
    let flush = std::thread::spawn(move || sink(&bytes("typed"), Some(3)));
    entered_at.recv().expect("the write is inside the store");

    // The person answers Discard now, on the window's thread; the write is not done.
    let discard = std::thread::spawn(move || {
        let mut tap = tap;
        tap.discarded();
        tap
    });
    std::thread::sleep(std::time::Duration::from_millis(100));
    go.send(()).expect("the write goes on");
    flush.join().expect("the flush ends");
    let mut tap = discard.join().expect("the discard ends");

    assert!(
        slow.inner.blobs.lock().unwrap().is_empty(),
        "the draft the flush wrote after the Discard began is deleted by the Discard"
    );
    // And one that starts after it finds the door shut.
    tap.keep(&bytes("a snapshot that was already on its way"));
    tap.sink()(&bytes("a flush that begins after"), Some(4));
    assert!(
        slow.inner.blobs.lock().unwrap().is_empty(),
        "nothing is written after a Discard"
    );
}

/// A late snapshot (asked before the Discard, answered after it) and the answer of an edit sent before it write nothing:
/// the text that was discarded is never put back.
#[test]
fn tap_a_late_snapshot_after_discard_writes_nothing() {
    let (fake, recovery) = store();
    let mut tap = Tap::new(recovery, FILE, 1);
    tap.edited(5);
    tap.keep(&bytes("typed"));
    assert!(
        fake.blobs.lock().unwrap().contains_key(FILE),
        "the draft is kept while typing"
    );

    tap.discarded();
    assert!(fake.blobs.lock().unwrap().is_empty(), "Discard deletes it");
    tap.keep(&bytes("the snapshot that was already on its way"));
    assert!(
        fake.blobs.lock().unwrap().is_empty(),
        "a late snapshot of the same text writes nothing"
    );
    // The helper's answer to a key pressed before the Discard comes after it, with a newer content id.
    tap.edited(6);
    tap.keep(&bytes("the snapshot after that answer"));
    assert!(
        fake.blobs.lock().unwrap().is_empty(),
        "the answer of an edit sent before the Discard is the same text: still nothing"
    );
    tap.sink()(&bytes("the quit's flush"), Some(6));
    assert!(fake.blobs.lock().unwrap().is_empty(), "the flush writes nothing either");
}

/// Only an edit sent AFTER the Discard opens the door again: what the person types next is theirs to keep.
#[test]
fn tap_an_edit_sent_after_a_discard_is_kept_as_a_draft_again() {
    let (fake, recovery) = store();
    let mut tap = Tap::new(recovery, FILE, 1);
    tap.edited(5);
    tap.discarded();
    tap.keep(&bytes("late"));
    assert!(fake.blobs.lock().unwrap().is_empty());
    tap.edit_sent();
    tap.edited(6);
    tap.keep(&bytes("typed again"));
    assert!(
        fake.blobs.lock().unwrap().contains_key(FILE),
        "a new edit is kept as a draft again"
    );
}

/// The fit-page zoom counts the room the recovery banner takes back in, and only while a banner shows (the editor's own
/// banners after a stop are banners too): a stage that is shorter by a banner is not a smaller page.
#[test]
fn the_zooms_fit_counts_the_banners_room_only_while_a_banner_shows() {
    use crate::frames::viewers::source::{FixtureViewerSource, board};
    let mut ui = crate::frames::viewers::Ui::open(Box::new(FixtureViewerSource::new()), board::DOCX)
        .expect("the fixture opens it");
    ui.office.edit = Some(EditUi::new(beebeeb_office_protocol::office::EditKind::Docx));
    ui.office.banner_room = 56.0;
    assert_eq!(words::room(&ui), 0.0, "no banner: no room");
    ui.office.recovery = Some(RecoveryOffer {
        at: "14:32".to_string(),
    });
    assert_eq!(words::room(&ui), 56.0, "the offer's banner");
    ui.office.recovery = None;
    ui.office.edit.as_mut().expect("the editor").stopped = true;
    assert_eq!(words::room(&ui), 56.0, "the editor's own banner after a stop");
    ui.office.edit = None;
    assert_eq!(words::room(&ui), 0.0, "no editor, no banner");
}

/// The drafts without a file are asked about until they were looked at, never for another session, and not for ever.
#[test]
fn the_drafts_are_asked_about_until_they_were_looked_at() {
    let asks = |answer: &dyn Fn(usize) -> Option<DraftsHome>| {
        let mut asked = 0;
        let made = until_home(
            || {
                asked += 1;
                answer(asked)
            },
            Duration::ZERO,
        );
        (asked, made)
    };
    let third = |asked: usize| Some(if asked < 3 { DraftsHome::NotYet } else { DraftsHome::Done(2) });
    assert_eq!(asks(&third), (3, 2));
    assert_eq!(asks(&|_| Some(DraftsHome::Done(0))), (1, 0), "at once");
    assert_eq!(asks(&|asked| (asked < 2).then_some(DraftsHome::NotYet)), (2, 0), "another session");
    assert_eq!(asks(&|_| Some(DraftsHome::NotYet)), (60, 0), "the lists never came");
}
