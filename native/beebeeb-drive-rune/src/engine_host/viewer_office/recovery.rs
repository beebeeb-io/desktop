//! The source's door to the engine's recovery store (`beebeeb_engine::app::office_recovery`): the snapshots the
//! editing session's helper hands over ([`Purpose::Snapshot`]) are kept as encrypted blobs on this PC, one per file, and
//! given back after an app crash. Child of `viewer_office.rs`.
//!
//! - **Keep:** [`Recovery::keep`] stores a snapshot's bytes (sealed by the engine under the account's key, bound to the
//!   file id) over the file's previous blob. [`Recovery::offer`] says when a file's blob is from; [`Recovery::open_kept`]
//!   hands the bytes back (the blob stays until a save or a discard, so a crash after a restore loses nothing);
//!   [`Recovery::pending`] lists the account's blobs (the notice after unlock).
//! - **Delete:** a save ([`Recovery::saved`]), a discard ([`Recovery::discard`]) and sign-out (the engine wipes the
//!   account's folder itself, `wipe_office_recovery_at_session_end`).
//! - **Session:** every call is made for the session the view was opened under; the engine refuses another one and
//!   another account's blob never opens (the blob is bound to the account's key).
//!
//! BLOCKS: the disk. A snapshot of the app's session is written by a thread of its own ([`Tap::keep_soon`]: the window is
//! being typed in); a look, a delete and what a lock seals are on the caller's. Must not: log a name, a path or a byte.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use beebeeb_engine::app::drafts_home::DraftsHome;
use beebeeb_engine::app::office_recovery::{
    RecoveryEntry, RecoveryRefused, split_after, split_content_id, stamp_draft, text_of,
};
use beebeeb_engine::app::{CredentialStores, Engine};

use super::*;
use crate::frames::viewers::source::RecoveryOffer;

/// The engine's recovery calls, as this module makes them (the app's: [`Engine`]; a test's fake).
pub(crate) trait Blobs: Send + Sync {
    fn put(
        &self,
        session: SessionGeneration,
        file_id: &str,
        base: i64,
        bytes: &Zeroizing<Vec<u8>>,
    ) -> Result<(), RecoveryRefused>;
    fn list(&self, session: SessionGeneration) -> Result<Vec<RecoveryEntry>, RecoveryRefused>;
    fn take(&self, session: SessionGeneration, file_id: &str) -> Result<Zeroizing<Vec<u8>>, RecoveryRefused>;
    fn discard(&self, session: SessionGeneration, file_id: &str) -> Result<(), RecoveryRefused>;
}

impl<C: CredentialStores> Blobs for Engine<C> {
    fn put(
        &self,
        session: SessionGeneration,
        file_id: &str,
        base: i64,
        bytes: &Zeroizing<Vec<u8>>,
    ) -> Result<(), RecoveryRefused> {
        self.put_office_snapshot_for(session, file_id, base, bytes)
    }

    fn list(&self, session: SessionGeneration) -> Result<Vec<RecoveryEntry>, RecoveryRefused> {
        self.office_snapshots_for(session)
    }

    fn take(&self, session: SessionGeneration, file_id: &str) -> Result<Zeroizing<Vec<u8>>, RecoveryRefused> {
        self.take_office_snapshot_for(session, file_id)
    }

    fn discard(&self, session: SessionGeneration, file_id: &str) -> Result<(), RecoveryRefused> {
        self.discard_office_snapshot_for(session, file_id)
    }
}

/// The view's engine, as the recovery store reaches it (the trait's calls; the engine's own `Blobs` impl is the
/// concrete one, this one is what the source holds).
pub(crate) struct EngineBlobs<E: ViewerEngine>(pub(crate) Arc<E>);

impl<E: ViewerEngine> Blobs for EngineBlobs<E> {
    fn put(
        &self,
        session: SessionGeneration,
        file_id: &str,
        base: i64,
        bytes: &Zeroizing<Vec<u8>>,
    ) -> Result<(), RecoveryRefused> {
        self.0.recovery_put(session, file_id, base, bytes)
    }

    fn list(&self, session: SessionGeneration) -> Result<Vec<RecoveryEntry>, RecoveryRefused> {
        self.0.recovery_list(session)
    }

    fn take(&self, session: SessionGeneration, file_id: &str) -> Result<Zeroizing<Vec<u8>>, RecoveryRefused> {
        self.0.recovery_take(session, file_id)
    }

    fn discard(&self, session: SessionGeneration, file_id: &str) -> Result<(), RecoveryRefused> {
        self.0.recovery_discard(session, file_id)
    }
}

/// Writes the bytes as the draft; `true`: they are on the disk ([`Tap::aside`]).
pub(crate) type Aside = Box<dyn FnOnce(&Zeroizing<Vec<u8>>) -> bool + Send>;

/// What a draft is stamped with now. `stamped`: content id 0 is the document as it was opened, so a draft that names an
/// id can be compared with it. Not after a save, a restore or a restart of the helper.
#[derive(Clone)]
struct Mark {
    base: i64,
    /// The save this was typed after, while its upload is not known to have landed.
    after: Option<String>,
    stamped: bool,
}

fn mark_of(mark: &Mutex<Mark>) -> MutexGuard<'_, Mark> {
    mark.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where one editing session's snapshots go: the file's recovery blob.
pub(crate) struct Tap {
    recovery: Recovery,
    file_id: String,
    /// Read at each write, also by the door a lock and a quit seal through ([`Tap::sink`]). Held for a moment only.
    mark: Arc<Mutex<Mark>>,
    /// The content id the saved document has (`None`: no save holds the session's document, e.g. a restored draft).
    clean: Option<u64>,
    /// The content id the editor last answered.
    last: Option<u64>,
    /// The gate was muted by a Discard, and no edit was sent since.
    dropped: bool,
    /// A sign-out finds the gate ([`end_drafts`]).
    listed: bool,
    /// The one lock every writer of this session's draft and a Discard share ([`Gate`]).
    gate: Arc<Gate>,
}

/// Whether this session may still write its file's draft, behind ONE lock that is held across every write and across
/// the Discard's mute-and-delete. A Discard (the leave question's, the quit question's, the banner's) mutes first and
/// deletes after, both under the lock: a write already in progress on another thread (the flush a lock or a quit asks
/// for runs on the host's worker) finishes before the delete and is deleted by it, and a write that starts later finds
/// the gate muted and writes nothing. A flag read and then written (check, then act) left that gap: the write passed
/// the check, the Discard muted and deleted, and the write then put the draft back (mac-268).
///
/// A snapshot the window hands over ([`Tap::keep_soon`]) waits in `next` until its thread has the lock. Whoever holds the
/// lock and drops the draft, or writes a newer one, forgets it there ([`Gate::forget_next`]): it is never written after.
#[derive(Default)]
pub(crate) struct Gate {
    door: Mutex<Door>,
    /// Held for a moment only, never across a write: handing a snapshot over does not wait for the disk. Lock order:
    /// `door` before `next`.
    next: Mutex<Next>,
}

#[derive(Default)]
struct Door {
    /// The person dropped what this session holds.
    muted: bool,
    /// The account is signed out and its drafts are deleted: nothing is written any more, whatever is sent after it.
    ended: bool,
    /// This session wrote a draft of the file. Back at the saved content, that draft is dropped. An older one (a
    /// crash's) found at open is not this flag's: it stays until Restore or Discard.
    kept: bool,
}

impl Door {
    fn shut(&self) -> bool {
        self.muted || self.ended
    }
}

#[derive(Default)]
struct Next {
    /// The newest snapshot handed over and not written yet.
    handed: Option<Handed>,
    /// A thread writes what is handed over, until it finds nothing.
    writing: bool,
}

struct Handed {
    base: i64,
    after: Option<String>,
    content: Option<u64>,
    bytes: Zeroizing<Vec<u8>>,
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, Door> {
        self.door.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next(&self) -> MutexGuard<'_, Next> {
        self.next.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For who holds the door: what was handed over and is not written yet is not written any more (it is wiped).
    fn forget_next(&self) {
        self.next().handed = None;
    }

    /// Write what was handed over last. `false`: nothing was.
    fn write_next(&self, recovery: &Recovery, file_id: &str) -> bool {
        let mut door = self.lock();
        let handed = {
            let mut next = self.next();
            let handed = next.handed.take();
            if handed.is_none() {
                next.writing = false;
            }
            handed
        };
        let Some(handed) = handed else { return false };
        if !door.shut() {
            door.kept |= seal_soon(|| {
                recovery.keep_at(file_id, handed.base, handed.after.as_deref(), handed.content, &handed.bytes)
            });
        }
        true
    }
}

/// The gates of the editors that hand their snapshots over, for a sign-out.
static GATES: Mutex<Vec<Weak<Gate>>> = Mutex::new(Vec::new());

/// The account is leaving, and its drafts are deleted right after this: a write that is under way ends first, and none
/// begins.
pub(super) fn end_drafts() {
    let gates: Vec<Arc<Gate>> = {
        let all = GATES.lock().unwrap_or_else(PoisonError::into_inner);
        all.iter().filter_map(Weak::upgrade).collect()
    };
    for gate in gates {
        let mut door = gate.lock();
        door.ended = true;
        gate.forget_next();
    }
}

impl Tap {
    pub(crate) fn new(recovery: Recovery, file_id: &str, base: i64) -> Tap {
        // A fresh session starts on the saved document, content id 0.
        Tap {
            recovery,
            file_id: file_id.to_string(),
            mark: Arc::new(Mutex::new(Mark { base, after: None, stamped: true })),
            clean: Some(0),
            last: None,
            dropped: false,
            listed: false,
            // A draft found at open is an older one: the person's to Restore or Discard, never dropped by a caret move
            // at the saved content. Only a draft this session writes is its own to drop ([`Door::kept`]).
            gate: Arc::default(),
        }
    }

    /// The saved content is another one now: whether a draft may name a content id goes with it ([`Mark`]).
    fn set_clean(&mut self, clean: Option<u64>) {
        self.clean = clean;
        mark_of(&self.mark).stamped = clean == Some(0);
    }

    fn mark(&self) -> Mark {
        mark_of(&self.mark).clone()
    }

    /// The door a lock and a quit seal through: `file_id`'s blob, for the session the store is bound to then, with the
    /// version and the stamp of that moment ([`Mark`]). A refusal only means no safety net. Silent after
    /// [`Tap::discarded`]. The write is made under the gate's lock, so a Discard that runs meanwhile waits for it and
    /// then deletes what it wrote.
    pub(crate) fn sink(&self) -> crate::engine_host::office_host::FlushSink {
        let (recovery, file_id) = (self.recovery.shared(), self.file_id.clone());
        let (mark, gate) = (self.mark.clone(), self.gate.clone());
        Arc::new(move |bytes, content| {
            let mut door = gate.lock();
            // Nothing to keep of what the person dropped.
            if door.shut() {
                return true;
            }
            let mark = mark_of(&mark).clone();
            let content = content.filter(|_| mark.stamped);
            let kept = seal_soon(|| recovery.keep_at(&file_id, mark.base, mark.after.as_deref(), content, bytes));
            if kept {
                door.kept = true;
                // What the window handed over before is older than this.
                gate.forget_next();
            }
            kept
        })
    }

    /// The whole document or text as the draft, before the other version takes its place. For a worker. `true`: on the
    /// disk, and from then on not this session's to drop: neither its close nor an undo to the saved content deletes it.
    pub(crate) fn aside(&self) -> Aside {
        let (recovery, file_id) = (self.recovery.shared(), self.file_id.clone());
        let (mark, gate) = (self.mark.clone(), self.gate.clone());
        Box::new(move |bytes: &Zeroizing<Vec<u8>>| {
            let mut door = gate.lock();
            if door.ended {
                return false;
            }
            // The person threw exactly this away before.
            if door.muted {
                return true;
            }
            let mark = mark_of(&mark).clone();
            let kept = seal_soon(|| recovery.keep_at(&file_id, mark.base, mark.after.as_deref(), None, bytes));
            if kept {
                door.kept = false;
                // What the window handed over before is not newer than this.
                gate.forget_next();
            }
            kept
        })
    }

    /// The view was held across a lock of the screen and the same lock opened: the blob calls, and the door a lock seals
    /// through, are for the session now. The gate (a Discard's mute) is the session's own and stays as it is.
    pub(crate) fn rebind(&self, session: SessionGeneration) {
        self.recovery.rebind(session);
    }

    /// Discard was chosen for this file: the gate is muted, then the draft is deleted, under the gate's lock. No
    /// draft of this session is written until an edit is sent after it ([`Tap::edit_sent`]): a snapshot that was
    /// already on its way, the flush at a lock or a quit, and the answer of an edit sent before it all find the gate
    /// muted. The editor that closes with this is never offered its draft again.
    pub(crate) fn discarded(&mut self) {
        let mut door = self.gate.lock();
        door.muted = true;
        door.kept = false;
        self.gate.forget_next();
        self.recovery.discard(&self.file_id);
        self.dropped = true;
    }

    /// An edit of the document was sent: what it changes is the person's own to keep, so drafts are written again.
    /// (The answer of an edit sent BEFORE a Discard does not unmute: it is the same text the person discarded.)
    pub(crate) fn edit_sent(&mut self) {
        // Only after a Discard: a write under way holds the gate, and a key does not wait for the disk.
        if std::mem::take(&mut self.dropped) {
            self.gate.lock().muted = false;
        }
    }

    /// The edits go on from version `base` (a save of an earlier state of them was stored), and from the save `after`
    /// while its upload is not known to have landed. `true`: either is another than before.
    pub(crate) fn based_on(&mut self, base: i64, after: Option<String>) -> bool {
        let mut mark = mark_of(&self.mark);
        let moved = mark.base != base || mark.after != after;
        mark.base = base;
        mark.after = after;
        moved
    }

    /// The editor holds content no save holds.
    pub(crate) fn typed_on(&self) -> bool {
        self.last.is_some() && !self.is_clean()
    }

    /// The draft on this PC is what the editor holds, at content id `content`: this session's own from now on.
    pub(crate) fn took_over(&mut self, content: u64) {
        self.gate.lock().kept = true;
        self.last = Some(content);
    }

    /// The session's document is the restored draft: no content id of it is a saved one.
    pub(crate) fn not_clean(&mut self) {
        self.set_clean(None);
    }

    /// The editor's helper restarted: its content ids start again at 0 on the bytes it reopened (the last snapshot), so
    /// no id of this session means the saved document any more, and the draft is no longer stamped with one.
    pub(crate) fn helper_restarted(&mut self) {
        self.set_clean(None);
        self.last = None;
    }

    fn is_clean(&self) -> bool {
        self.clean.is_some() && self.last == self.clean
    }

    fn drop_draft(&mut self) {
        let mut door = self.gate.lock();
        self.gate.forget_next();
        if std::mem::take(&mut door.kept) {
            self.recovery.discard(&self.file_id);
        }
    }

    /// Keep `bytes` as the blob. A refusal only means the safety net is missing; the document goes on. Nothing is
    /// kept while the editor's content is the saved one (a late snapshot of an earlier state is not a draft).
    /// `false`: refused, so nothing on disk holds these bytes.
    pub(crate) fn keep(&mut self, bytes: &Zeroizing<Vec<u8>>) -> bool {
        if self.is_clean() {
            return true;
        }
        let mut door = self.gate.lock();
        if door.shut() {
            return true;
        }
        // The content id stamps the draft only while content 0 is the opened version ([`Mark`]).
        let mark = self.mark();
        let content = self.last.filter(|_| mark.stamped);
        let kept = self.recovery.keep_at(&self.file_id, mark.base, mark.after.as_deref(), content, bytes);
        door.kept |= kept;
        kept
    }

    /// As [`Tap::keep`], written by a thread of its own: sealing a document and syncing it takes longer than a frame. The
    /// newest snapshot takes the place of one that still waits. The gate decides at the write, as for every other one,
    /// and a close writes what still waits ([`Tap::closing`]).
    pub(crate) fn keep_soon(&mut self, bytes: Zeroizing<Vec<u8>>) {
        if self.is_clean() {
            return;
        }
        if !std::mem::replace(&mut self.listed, true) {
            let mut all = GATES.lock().unwrap_or_else(PoisonError::into_inner);
            all.retain(|gate| gate.strong_count() > 0);
            all.push(Arc::downgrade(&self.gate));
        }
        let mark = self.mark();
        let start = {
            let mut next = self.gate.next();
            next.handed = Some(Handed {
                base: mark.base,
                after: mark.after,
                content: self.last.filter(|_| mark.stamped),
                bytes,
            });
            !std::mem::replace(&mut next.writing, true)
        };
        if !start {
            return;
        }
        let (gate, recovery, file_id) = (self.gate.clone(), self.recovery.shared(), self.file_id.clone());
        let started = std::thread::Builder::new()
            .name("office-draft".into())
            .spawn(move || while gate.write_next(&recovery, &file_id) {});
        if started.is_err() {
            while self.gate.write_next(&self.recovery, &self.file_id) {}
        }
    }

    /// A snapshot that was handed over is on the disk when this returns: the draft is asked about.
    pub(crate) fn settle(&self) {
        self.gate.write_next(&self.recovery, &self.file_id);
    }

    /// The editor answered content id `content`: back at the saved one, the draft is dropped.
    pub(crate) fn edited(&mut self, content: u64) {
        self.last = Some(content);
        if self.is_clean() {
            self.drop_draft();
        }
    }

    /// The server confirmed a save of content id `content` (`Settled::Saved`): that is the saved document now. Never
    /// at the handover of the bytes: a save that answers Conflict or fails leaves the draft as the only copy.
    pub(crate) fn saved(&mut self, content: u64) {
        self.set_clean(Some(content));
        if self.is_clean() {
            self.drop_draft();
        }
    }

    /// A save of content id `content` is stored on this PC, not sent yet (`Settled::Queued`): nothing is unsaved, but
    /// the draft on disk is the landing check's to drop (`discard_blob_before`), once the upload is in Beebeeb.
    pub(crate) fn queued(&mut self, content: u64) {
        self.set_clean(Some(content));
        let mut door = self.gate.lock();
        door.kept = false;
        if self.is_clean() {
            // A snapshot that still waits is not newer than what is stored.
            self.gate.forget_next();
        }
    }

    /// Edits no confirmed save holds.
    #[cfg(test)]
    pub(crate) fn unsaved(&self) -> bool {
        !self.is_clean()
    }

    /// The editor closes: a draft equal to the saved document goes, and a snapshot that still waits is written now, so
    /// nothing is written once the document is closed.
    pub(crate) fn closing(&mut self) {
        if self.is_clean() {
            self.drop_draft();
        } else {
            self.settle();
        }
    }
}

impl<E: ViewerEngine> EngineViewerSource<E> {
    /// The recovery store for the session now. `None`: no session.
    fn office_recovery_store(&self) -> Option<Recovery> {
        self.engine
            .has_session()
            .then(|| Recovery::new(Arc::new(EngineBlobs(self.engine.clone())), self.engine.session_turn()))
    }

    /// When this PC's kept editing of `file_id` is from (the offer). Only for the editor of that file.
    pub(in crate::engine_host::viewer) fn office_recovery(&self, file_id: &str) -> Option<RecoveryOffer> {
        // A fresh editing session of the file starts on the opened version at content id 0.
        let opened = self
            .office
            .shown
            .as_ref()
            .filter(|shown| shown.file_id == file_id && !shown.ended)
            .map(|shown| (shown.base, 0u64));
        let store = self.office_recovery_store()?;
        let view = self.office_view(file_id);
        if let Some(tap) = view.and_then(|view| view.tap.as_ref()) {
            tap.settle();
        }
        let offer = store.offer_against(file_id, opened);
        if let Some(view) = view {
            view.draft_looked_at(offer.is_some());
        }
        offer
    }

    /// The account's kept editings, newest first, for the notice after unlock (the shell's hook calls this).
    pub(in crate::engine_host::viewer) fn office_recovery_pending(&self) -> Vec<Pending> {
        self.office_recovery_store()
            .map(|store| store.pending())
            .unwrap_or_default()
    }

    /// The kept editings of `ids` whose file is not here any more become files, on a worker: it waits until the account's
    /// lists were read since now, and ends with this session.
    pub(in crate::engine_host::viewer) fn office_drafts_go_home(&self, ids: Vec<String>) {
        let (engine, session, since) = (self.engine.clone(), self.engine.session_turn(), Instant::now());
        let started = std::thread::Builder::new().name("viewer-drafts-home".into()).spawn(move || {
            let ask = || {
                let at = chrono::Local::now().format("%H:%M").to_string();
                (engine.session_turn() == session)
                    .then(|| engine.drafts_go_home(session, &ids, since, &crate::engine_host::viewer::this_pc(), &at))
            };
            if until_home(ask, HOME_ASKED_EVERY) > 0 {
                engine.wake();
            }
        });
        if started.is_err() {
            log("viewer: could not start the worker for kept drafts");
        }
    }

    /// Whether what is typed in `file_id` and not saved is sealed on this PC as it is now (asked while the app is
    /// locked: a quit then may go on). A text editor answers with its own draft, an Office editor with its worker.
    pub(in crate::engine_host::viewer) fn draft_is_safe(&self, file_id: &str) -> bool {
        match &self.draft {
            Some(draft) => draft.safe(),
            None => {
                let shown = self.office.shown.as_ref().filter(|shown| shown.file_id == file_id);
                shown.and_then(|shown| shown.view.as_ref()).is_some_and(OfficeView::draft_sealed)
            }
        }
    }

    /// Drop the kept editing of `file_id`. The open editor of the file goes first: its draft door is muted and the
    /// draft deleted under one lock (`Tap::discarded`), so no write of it (a snapshot on its way, the flush a lock or a
    /// quit asks for) can come after the delete. Then the store is asked once more, for a draft this editor did not
    /// write (an older session's, a crash's): the door is already shut, so that delete is the last word.
    pub(in crate::engine_host::viewer) fn office_discard_recovery(&mut self, file_id: &str) {
        if let Some(view) = self
            .office
            .shown
            .as_mut()
            .filter(|shown| shown.file_id == file_id)
            .and_then(|shown| shown.view.as_mut())
        {
            view.recovery_discarded();
        }
        if let Some(draft) = &self.draft {
            draft.discard();
        }
        if let Some(store) = self.office_recovery_store() {
            store.discard(file_id);
        }
    }

    /// The person chose to drop what they typed in `file_id` and to leave (the leave question's Discard changes, the
    /// quit question's Discard and quit), or closed the file under the band of what was set aside for the other version
    /// (opening that version drops no draft): its draft goes with it, durably
    /// ([`Self::office_discard_recovery`]), and the log says so once, with whether a draft was there and that none is
    /// left. `how` is a fixed word, never a name.
    pub(in crate::engine_host::viewer) fn office_discard_unsaved(&mut self, file_id: &str, how: &str) {
        let store = self.office_recovery_store();
        let before = store.as_ref().is_some_and(|store| store.has(file_id));
        self.office_discard_recovery(file_id);
        let after = store.as_ref().is_some_and(|store| store.has(file_id));
        crate::office_log::draft_discarded(how, before, after);
    }

    /// Open the kept editing of `file_id` in the editor instead of the file's own bytes: a new session starts on the
    /// blob (the old one ends), and the editor is told `Restored{at}`. The blob stays until a save or a discard.
    /// `false`: not the open editor of this file, a save is on its way, or there is no blob.
    pub(in crate::engine_host::viewer) fn office_restore(&mut self, file_id: &str) -> bool {
        let Some(store) = self.office_recovery_store() else {
            return false;
        };
        let session = self.engine.session_turn();
        let account = self.engine.account();
        let busy = self.changes.busy || self.office.work.is_saving();
        let Some(shown) = self
            .office
            .shown
            .as_mut()
            .filter(|shown| !busy && shown.file_id == file_id && !shown.ended && shown.session == session)
            .filter(|shown| shown.account == account && shown.view.is_some())
        else {
            return false;
        };
        let Some(kind) = shown.edit else {
            return false;
        };
        let (Some(offer), Some((after, bytes))) = (store.offer(file_id), store.open_kept(file_id)) else {
            return false;
        };
        // The restored edits come from the blob's version: a save is sent from it, so a newer server version answers
        // Conflict instead of being overwritten.
        let blob_base = store.base_of(file_id).unwrap_or(shown.base);
        // A waiting save another program made, which the draft was not typed after, is not this document's any more: the
        // next Save waits for it and then asks.
        let starts_over = self.engine.restores(session, file_id, shown.epoch, after.as_deref());
        shown.restored_base = (starts_over || blob_base != shown.base).then_some(blob_base);
        if starts_over {
            shown.staged = None;
            self.office.work.forget_unconfirmed();
        }
        let waker = self.engine.clone();
        let wake: crate::engine_host::office_host::Wake = Arc::new(move || waker.wake());
        let scratch = self.engine.office_scratch(session);
        let mut view = (self.office.edit_opener)(&shown.helper, kind, bytes, wake, scratch);
        view.set_kept(shown.kept);
        view.set_recovery_restored(store, file_id, blob_base, after.filter(|_| !starts_over));
        view.push_answer(EditAnswer::Restored {
            at: offer.at,
            content: None,
        });
        if let Some(mut old) = shown.view.replace(view) {
            old.close(CloseWhy::Closed);
        }
        true
    }
}

/// A text the editor's draft holds.
pub(crate) struct KeptText {
    pub(crate) text: Zeroizing<String>,
    /// The version it was typed on.
    pub(crate) base: i64,
    /// The save it was typed after, when its upload was not known to have landed.
    pub(crate) after: Option<String>,
    /// The draft's time of day, "14:32".
    pub(crate) at: String,
}

/// Seal at the end of a session or of the process: a refusal can be the engine's lock held for a moment by another
/// call, so it is asked again for a short while.
pub(super) fn seal_soon(mut seal: impl FnMut() -> bool) -> bool {
    for _ in 0..10 {
        if seal() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// A look at the store as a document opens: a refusal can be the engine's lock held for a moment, as in [`seal_soon`], and
/// a draft that is not seen is not offered. `None`: nothing there, or not to be had.
fn look_soon<T>(mut look: impl FnMut() -> Result<T, RecoveryRefused>) -> Option<T> {
    for _ in 0..10 {
        match look() {
            Ok(seen) => return Some(seen),
            Err(RecoveryRefused::NotSignedIn) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    }
    None
}

/// How often, and how many times, the drafts without a file are asked about after an unlock. The next unlock asks again.
const HOME_ASKED_EVERY: Duration = Duration::from_secs(10);
const HOME_ASKED_AT_MOST: usize = 60;

/// Ask at once and then every `pause`, until the drafts were looked at. `None`: the session is another one, and the asking
/// ends. How many drafts became files.
fn until_home(mut ask: impl FnMut() -> Option<DraftsHome>, pause: Duration) -> usize {
    for asked in 0..HOME_ASKED_AT_MOST {
        if asked > 0 {
            std::thread::sleep(pause);
        }
        match ask() {
            Some(DraftsHome::NotYet) => {}
            Some(DraftsHome::Done(made)) => return made,
            None => return 0,
        }
    }
    0
}

/// A file with a blob, as the notice after unlock names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pending {
    pub(crate) file_id: String,
    /// The blob's time of day, "14:32".
    pub(crate) at: String,
}

/// The recovery store for one session's view. The session is a cell the door a lock seals through
/// ([`Tap::sink`]) shares: a view held across a lock of the screen is stamped for the session after it
/// ([`Recovery::rebind`]), and the next lock still seals under the session that is then current.
pub(crate) struct Recovery {
    blobs: Arc<dyn Blobs>,
    session: Arc<std::sync::Mutex<SessionGeneration>>,
}

impl Recovery {
    pub(crate) fn new(blobs: Arc<dyn Blobs>, session: SessionGeneration) -> Self {
        Recovery {
            blobs,
            session: Arc::new(std::sync::Mutex::new(session)),
        }
    }

    /// The same store for another thread: the session cell is shared.
    fn shared(&self) -> Recovery {
        Recovery {
            blobs: self.blobs.clone(),
            session: self.session.clone(),
        }
    }

    /// The session every call of this store is made for.
    fn session(&self) -> SessionGeneration {
        *self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The view was held across a lock of the screen and the same lock opened: its calls are for the session now, also
    /// those of the door a lock seals through, which shares the cell.
    pub(crate) fn rebind(&self, session: SessionGeneration) {
        *self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = session;
    }

    /// Keep a snapshot of `file_id` (edited from version `base`) as its one blob. `false`: not kept (the disk or the
    /// session refused); the document goes on, only the safety net is missing.
    #[cfg(test)]
    pub(crate) fn keep(&self, file_id: &str, base: i64, bytes: &Zeroizing<Vec<u8>>) -> bool {
        self.keep_at(file_id, base, None, None, bytes)
    }

    /// As [`Recovery::keep`], with the save the snapshot was typed after (`None`: none that waits) and the editor content
    /// id it was taken at (`None`: not known).
    pub(crate) fn keep_at(
        &self,
        file_id: &str,
        base: i64,
        after: Option<&str>,
        content: Option<u64>,
        bytes: &Zeroizing<Vec<u8>>,
    ) -> bool {
        if after.is_none() && content.is_none() {
            return self.blobs.put(self.session(), file_id, base, bytes).is_ok();
        }
        self.blobs
            .put(self.session(), file_id, base, &stamp_draft(after, content, bytes))
            .is_ok()
    }

    /// A draft without a content id (written before the id existed) whose package bytes equal `opened`, the bytes
    /// of the version just opened, is the opened document: it is dropped. `true`: dropped.
    pub(crate) fn drop_if_same(&self, file_id: &str, opened: &[u8]) -> bool {
        let Ok(plain) = self.blobs.take(self.session(), file_id) else {
            return false;
        };
        let (content, package) = split_content_id(&plain);
        if content.is_none() && package == opened && text_of(&plain).is_none() {
            self.discard(file_id);
            return true;
        }
        false
    }

    /// A door as [`Tap::sink`]'s, with a fixed version and no gate. With `stamped`, the draft carries the content id it was taken at (as [`Tap::keep`]'s does; not for a restored
    /// draft, whose ids mean nothing against a saved version).
    #[cfg(test)]
    pub(crate) fn sink(&self, file_id: &str, base: i64, stamped: bool) -> crate::engine_host::office_host::FlushSink {
        let recovery = self.shared();
        let file_id = file_id.to_string();
        Arc::new(move |bytes, content| {
            seal_soon(|| recovery.keep_at(&file_id, base, None, content.filter(|_| stamped), bytes))
        })
    }

    /// The file has a blob.
    pub(crate) fn has(&self, file_id: &str) -> bool {
        self.blobs
            .list(self.session())
            .is_ok_and(|entries| entries.iter().any(|entry| entry.file_id == file_id))
    }

    /// When the file's blob is from, if there is one.
    pub(crate) fn offer(&self, file_id: &str) -> Option<RecoveryOffer> {
        self.offer_against(file_id, None)
    }

    /// As [`Recovery::offer`], for a file opened at version `opened.0` whose editor content id is `opened.1`: a draft
    /// taken at that same content (same base version, same content id) is the opened document, so it is dropped and
    /// nothing is offered. A blob without a content id (an old one) is always offered.
    pub(crate) fn offer_against(&self, file_id: &str, opened: Option<(i64, u64)>) -> Option<RecoveryOffer> {
        let entries = look_soon(|| self.blobs.list(self.session()))?;
        let entry = entries.iter().find(|entry| entry.file_id == file_id)?;
        let kept = look_soon(|| self.blobs.take(self.session(), file_id));
        // A text's draft (the file was a text when it was typed) is not this editor's to open or to drop.
        if kept.as_ref().is_some_and(|plain| text_of(plain).is_some()) {
            return None;
        }
        if let Some((base, content)) = opened
            && entry.base == base
            && kept.and_then(|plain| split_content_id(&plain).0) == Some(content)
        {
            self.discard(file_id);
            return None;
        }
        Some(RecoveryOffer {
            at: clock(entry.saved_at),
        })
    }

    /// The text the file's blob holds, when it is from and the version it was typed on. `Ok(None)`: no blob, or a
    /// document's. `Err`: the store could not be asked now.
    pub(crate) fn text(&self, file_id: &str) -> Result<Option<KeptText>, RecoveryRefused> {
        let entries = self.blobs.list(self.session())?;
        let Some(entry) = entries.iter().find(|entry| entry.file_id == file_id) else {
            return Ok(None);
        };
        let plain = match self.blobs.take(self.session(), file_id) {
            Ok(plain) => plain,
            Err(RecoveryRefused::NotFound) => return Ok(None),
            Err(refused) => return Err(refused),
        };
        Ok(text_of(&plain).map(|text| KeptText {
            text: Zeroizing::new(text.to_string()),
            base: entry.base,
            after: split_after(&plain).0.map(str::to_string),
            at: clock(entry.saved_at),
        }))
    }

    /// The version the file's blob was edited from.
    pub(crate) fn base_of(&self, file_id: &str) -> Option<i64> {
        let entries = self.blobs.list(self.session()).ok()?;
        entries
            .iter()
            .find(|entry| entry.file_id == file_id)
            .map(|entry| entry.base)
    }

    /// The file's blob: the save it was typed after, when it names one, and the package without a mark. The blob stays
    /// until a save or [`Recovery::discard`].
    pub(crate) fn open_kept(&self, file_id: &str) -> Option<(Option<String>, Zeroizing<Vec<u8>>)> {
        let plain = self.blobs.take(self.session(), file_id).ok()?;
        if text_of(&plain).is_some() {
            return None;
        }
        let after = split_after(&plain).0.map(str::to_string);
        let package = split_content_id(&plain).1;
        if package.len() == plain.len() {
            return Some((after, plain));
        }
        let package = Zeroizing::new(package.to_vec());
        Some((after, package))
    }

    /// The package of the file's blob ([`Recovery::open_kept`]).
    #[cfg(test)]
    pub(crate) fn restore(&self, file_id: &str) -> Option<Zeroizing<Vec<u8>>> {
        self.open_kept(file_id).map(|(_, bytes)| bytes)
    }

    /// Delete the file's blob (Discard).
    pub(crate) fn discard(&self, file_id: &str) {
        let _ = self.blobs.discard(self.session(), file_id);
    }

    /// A save landed: the blob is no longer needed.
    #[cfg(test)]
    pub(crate) fn saved(&self, file_id: &str) {
        self.discard(file_id);
    }

    /// The account's blobs, newest first (empty when the session does not allow it).
    pub(crate) fn pending(&self) -> Vec<Pending> {
        let mut entries = self.blobs.list(self.session()).unwrap_or_default();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.saved_at));
        entries
            .into_iter()
            .map(|entry| Pending {
                at: clock(entry.saved_at),
                file_id: entry.file_id,
            })
            .collect()
    }
}

fn clock(saved_at: i64) -> String {
    clock_words(UNIX_EPOCH + Duration::from_secs(saved_at.max(0) as u64))
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;

#[cfg(test)]
mod content_id_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake(Mutex<BTreeMap<String, (i64, Vec<u8>)>>);

    impl Blobs for Fake {
        fn put(
            &self,
            _: SessionGeneration,
            id: &str,
            base: i64,
            bytes: &Zeroizing<Vec<u8>>,
        ) -> Result<(), RecoveryRefused> {
            self.0.lock().unwrap().insert(id.to_string(), (base, bytes.to_vec()));
            Ok(())
        }
        fn list(&self, _: SessionGeneration) -> Result<Vec<RecoveryEntry>, RecoveryRefused> {
            let map = self.0.lock().unwrap();
            Ok(map
                .iter()
                .map(|(id, (base, _))| RecoveryEntry {
                    file_id: id.clone(),
                    saved_at: 0,
                    base: *base,
                })
                .collect())
        }
        fn take(&self, _: SessionGeneration, id: &str) -> Result<Zeroizing<Vec<u8>>, RecoveryRefused> {
            self.0
                .lock()
                .unwrap()
                .get(id)
                .map(|(_, b)| Zeroizing::new(b.clone()))
                .ok_or(RecoveryRefused::NotFound)
        }
        fn discard(&self, _: SessionGeneration, id: &str) -> Result<(), RecoveryRefused> {
            self.0.lock().unwrap().remove(id);
            Ok(())
        }
    }

    fn store() -> (Arc<Fake>, Recovery) {
        let fake = Arc::new(Fake::default());
        let blobs: Arc<dyn Blobs> = fake.clone();
        (fake, Recovery::new(blobs, SessionGeneration::for_test(1)))
    }

    fn bytes(s: &str) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(s.as_bytes().to_vec())
    }

    #[test]
    fn a_draft_at_the_opened_content_shows_no_band_and_is_dropped() {
        let (fake, r) = store();
        assert!(r.keep_at("f", 4, None, Some(0), &bytes("same")));
        assert!(r.offer_against("f", Some((4, 0))).is_none());
        assert!(fake.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_differing_draft_shows_the_band_and_restores_without_the_stamp() {
        let (fake, r) = store();
        assert!(r.keep_at("f", 4, None, Some(7), &bytes("typed")));
        assert!(r.offer_against("f", Some((4, 0))).is_some());
        assert_eq!(r.restore("f").unwrap().as_slice(), b"typed");
        // Another base version: not the opened document either.
        assert!(r.keep_at("g", 3, None, Some(0), &bytes("older")));
        assert!(r.offer_against("g", Some((4, 0))).is_some());
        assert_eq!(fake.0.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_draft_flushed_at_quit_carries_the_content_id_and_shows_no_band_when_it_equals_the_saved_content() {
        let (fake, r) = store();
        // Typed (content 3): the flushed draft is stamped, differs from the opened content, so the band shows.
        r.sink("f", 4, true)(&bytes("typed"), Some(3));
        assert_eq!(
            split_content_id(&Zeroizing::new(fake.0.lock().unwrap().get("f").unwrap().1.clone())).0,
            Some(3)
        );
        assert!(r.offer_against("f", Some((4, 0))).is_some());
        // Undo all (content 0): the flushed draft equals the saved content, so reopening shows no band.
        r.sink("g", 4, true)(&bytes("same"), Some(0));
        assert!(r.offer_against("g", Some((4, 0))).is_none());
        assert!(!fake.0.lock().unwrap().contains_key("g"));
        // A restored session's flush is not stamped.
        r.sink("h", 4, false)(&bytes("restored"), Some(0));
        assert!(r.offer_against("h", Some((4, 0))).is_some());
        assert_eq!(r.restore("h").unwrap().as_slice(), b"restored");
    }

    #[test]
    fn an_idless_draft_equal_to_the_opened_bytes_is_dropped_and_a_differing_one_stays() {
        let (fake, r) = store();
        assert!(r.keep("f", 4, &bytes("same")));
        assert!(r.keep("g", 4, &bytes("typed")));
        assert!(r.drop_if_same("f", b"same"));
        assert!(r.offer_against("f", Some((4, 0))).is_none());
        assert!(!fake.0.lock().unwrap().contains_key("f"));
        assert!(!r.drop_if_same("g", b"same"));
        assert!(r.offer_against("g", Some((4, 0))).is_some());
        // A stamped draft is judged by its content id, not by bytes.
        assert!(r.keep_at("h", 4, None, Some(7), &bytes("same")));
        assert!(!r.drop_if_same("h", b"same"));
    }

    #[test]
    fn an_old_blob_without_the_field_shows_the_band_as_before() {
        let (fake, r) = store();
        assert!(r.keep("f", 4, &bytes("old")));
        assert!(r.offer_against("f", Some((4, 0))).is_some());
        assert_eq!(r.restore("f").unwrap().as_slice(), b"old");
        assert_eq!(fake.0.lock().unwrap().len(), 1);
    }
}
