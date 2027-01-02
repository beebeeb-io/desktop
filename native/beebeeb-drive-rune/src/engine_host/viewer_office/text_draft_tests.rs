//! The text editor's draft against a store in memory: what is written, what is not, and what a discard leaves.

use std::collections::BTreeMap;

use beebeeb_engine::app::office_recovery::{RecoveryEntry, text_of};

use super::super::recovery::Blobs;
use super::*;

const FILE: &str = "11111111-1111-4111-8111-111111111111";

#[derive(Default)]
struct Store {
    blobs: Mutex<BTreeMap<String, (i64, Vec<u8>)>>,
    refuses: std::sync::atomic::AtomicBool,
    writes: AtomicUsize,
}

impl Store {
    fn text(&self) -> Option<(i64, String)> {
        let blobs = lock(&self.blobs);
        let (base, plain) = blobs.get(FILE)?;
        Some((*base, text_of(plain).expect("a text's blob").to_string()))
    }
}

impl Blobs for Store {
    fn put(&self, _: SessionGeneration, id: &str, base: i64, bytes: &Zeroizing<Vec<u8>>) -> Result<(), RecoveryRefused> {
        if self.refuses.load(Ordering::SeqCst) {
            return Err(RecoveryRefused::Failed);
        }
        self.writes.fetch_add(1, Ordering::SeqCst);
        lock(&self.blobs).insert(id.to_string(), (base, bytes.to_vec()));
        Ok(())
    }
    fn list(&self, _: SessionGeneration) -> Result<Vec<RecoveryEntry>, RecoveryRefused> {
        let blobs = lock(&self.blobs);
        let entry = |(id, (base, _)): (&String, &(i64, Vec<u8>))| RecoveryEntry {
            file_id: id.clone(),
            saved_at: 0,
            base: *base,
        };
        Ok(blobs.iter().map(entry).collect())
    }
    fn take(&self, _: SessionGeneration, id: &str) -> Result<Zeroizing<Vec<u8>>, RecoveryRefused> {
        let blobs = lock(&self.blobs);
        blobs.get(id).map(|(_, plain)| Zeroizing::new(plain.clone())).ok_or(RecoveryRefused::NotFound)
    }
    fn discard(&self, _: SessionGeneration, id: &str) -> Result<(), RecoveryRefused> {
        lock(&self.blobs).remove(id);
        Ok(())
    }
}

fn recovery(store: &Arc<Store>) -> Recovery {
    Recovery::new(store.clone(), SessionGeneration::for_test(1))
}

fn editor(store: &Arc<Store>) -> TextDraft {
    TextDraft::new(recovery(store), Some("someone".into()), FILE, "saved", "saved", 3, None, false)
}

#[test]
fn what_is_typed_is_kept_once_per_change_and_goes_when_it_is_the_saved_text_again() {
    let store = Arc::new(Store::default());
    let draft = editor(&store);
    assert!(draft.shared.seal() && store.text().is_none(), "nothing typed, nothing written");
    draft.note("typed", true);
    assert!(!draft.safe());
    assert!(draft.shared.seal() && draft.safe());
    assert_eq!(store.text(), Some((3, "typed".into())));
    assert!(draft.shared.seal());
    assert_eq!(store.writes.load(Ordering::SeqCst), 1, "the same text is not written again");
    draft.note("saved", false);
    assert!(draft.shared.seal());
    assert!(store.text().is_none());
}

#[test]
fn a_refused_write_is_not_safe_and_leaves_the_earlier_draft() {
    let store = Arc::new(Store::default());
    let draft = editor(&store);
    draft.note("one", true);
    assert!(draft.shared.seal());
    store.refuses.store(true, Ordering::SeqCst);
    draft.note("two", true);
    assert!(!draft.shared.seal());
    assert!(!draft.safe());
    assert_eq!(store.text(), Some((3, "one".into())));
}

#[test]
fn a_discarded_text_is_not_written_again_until_something_is_typed() {
    let store = Arc::new(Store::default());
    let draft = editor(&store);
    draft.note("typed", true);
    assert!(draft.shared.seal());
    draft.discard();
    // The quit's own look at the same text.
    draft.note("typed", true);
    assert!(draft.shared.seal() && draft.safe());
    assert!(store.text().is_none());
    draft.note("typed again", true);
    assert!(draft.shared.seal());
    assert_eq!(store.text(), Some((3, "typed again".into())));
}

#[test]
fn a_save_under_newer_typing_moves_the_draft_to_the_new_version() {
    let store = Arc::new(Store::default());
    let draft = editor(&store);
    draft.note("sent and more", true);
    assert!(draft.shared.seal());
    draft.saved("sent", 4, Some("w".into()));
    assert!(!draft.safe(), "the draft still names the earlier version");
    assert!(draft.shared.seal());
    assert_eq!(store.text(), Some((4, "sent and more".into())));
    let kept = recovery(&store).text(FILE).ok().flatten().expect("offered");
    assert_eq!(kept.after.as_deref(), Some("w"), "typed after that save");
}

#[test]
fn a_restored_draft_keeps_its_version_and_goes_with_an_undo_to_the_saved_text() {
    let store = Arc::new(Store::default());
    let earlier = editor(&store);
    earlier.note("typed", true);
    assert!(earlier.shared.seal());
    drop(earlier);
    let kept = recovery(&store).text(FILE).ok().flatten().expect("offered");
    assert_eq!((kept.text.as_str(), kept.base), ("typed", 3));
    // The file is at another version now.
    let draft = TextDraft::new(recovery(&store), None, FILE, "newer", &kept.text, kept.base, None, true);
    assert!(draft.safe(), "it is on this PC already");
    draft.note("typed, more", true);
    assert!(draft.shared.seal());
    assert_eq!(store.text(), Some((3, "typed, more".into())));
    draft.note("newer", false);
    assert!(draft.shared.seal());
    assert!(store.text().is_none());
}

#[test]
fn a_text_that_was_set_aside_stays_when_its_editor_goes() {
    let store = Arc::new(Store::default());
    let draft = editor(&store);
    draft.note("typed", true);
    let aside = draft.aside();
    assert!(aside("typed"));
    drop(draft);
    assert_eq!(store.text(), Some((3, "typed".into())));

    // Typed again after a discard: the person's own to keep.
    let draft = editor(&store);
    draft.note("dropped", true);
    draft.discard();
    draft.note("typed again", true);
    let aside = draft.aside();
    assert!(aside("typed again"));
    assert_eq!(store.text(), Some((3, "typed again".into())));

    store.refuses.store(true, Ordering::SeqCst);
    let aside = draft.aside();
    assert!(!aside("more"));
    assert_eq!(store.text(), Some((3, "typed again".into())));
}

#[test]
fn a_sign_out_ends_every_write() {
    let store = Arc::new(Store::default());
    let draft = editor(&store);
    draft.note("typed", true);
    lock(&draft.shared.typed).ended = true;
    assert!(draft.shared.seal());
    assert!(store.text().is_none());
}

/// A document's draft is never a text's, and the other way round.
#[test]
fn an_office_editor_neither_opens_nor_drops_a_texts_draft() {
    let store = Arc::new(Store::default());
    let draft = editor(&store);
    draft.note("typed", true);
    assert!(draft.shared.seal());
    let office = recovery(&store);
    assert!(office.offer_against(FILE, Some((3, 0))).is_none());
    assert!(office.restore(FILE).is_none());
    assert!(!office.drop_if_same(FILE, b"typed"));
    assert!(store.text().is_some());
    lock(&store.blobs).insert(FILE.into(), (3, b"PK a package".to_vec()));
    assert!(office.text(FILE).is_ok_and(|kept| kept.is_none()));
}
