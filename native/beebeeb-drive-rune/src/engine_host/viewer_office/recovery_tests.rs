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

#[test]
fn tap_back_at_saved_drops_a_draft_it_did_not_write() {
    let (fake, recovery) = store();
    recovery.keep(FILE, 1, &bytes("older crash"));
    let mut tap = Tap::new(recovery, FILE, 1);
    tap.edited(0);
    assert!(
        fake.blobs.lock().unwrap().is_empty(),
        "back at the saved content: the older draft goes too"
    );
}
