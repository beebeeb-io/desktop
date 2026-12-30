//! The engine source's editor: the `ViewerSource` editor methods over the open file's editing session
//! (`OfficeHost`, through [`OfficeView`]), the save and its conflict, and New document. Child of `viewer_office.rs`.
//!
//! - **Edits** (`edit`, `hit`, `copy_selection`, `layouts`, `insert_image`, `poll_edit`) go to the session of the open
//!   file, only while its session is the session (as every accessor of the Office arm). The answers wait in the view
//!   and come by `poll_edit`; an `Edited` changed what the view holds first (`OfficeView::apply_edited`).
//! - **Save** (`save_document`, `resolve_document`) rides the text save's road: the press takes the stamp (session,
//!   account, opening, the engine's opening epoch) and the base, asks the session for the document's bytes
//!   (`SaveSize`), and once they are here (the window's poll, every frame) a worker makes the engine call
//!   (`save_office_for`, `save_office_copy_for`) for that stamp. The answer comes by `settled`, through the same checks
//!   as a text's: another session, an earlier opening, a lock between. Until it does the source is busy, so the file is
//!   not opened again meanwhile. A failure at any step (the session refused, the helper stopped, the session moved)
//!   settles as not done and ends the busy state. The engine reads the package again before it stores anything.
//!   - A file that came in through a file request is never written over: its save is a copy next to it, as Keep both.
//!   - A document that is not here, or not the account's to change, any more: its save is a new file in Files
//!     (`save_at_the_top`), and the window goes on in that one.
//!   - Keep mine: saved from the version the file is at now (`edit_facts` on the worker). Keep both: a copy next to it,
//!     under this PC's name. Keep theirs: the document is kept as the draft first, then the file is opened again as
//!     Beebeeb has it (`office_open_theirs`), and the window offers the draft.
//!   - The answer's body is the document as it is on screen (`OfficeView::body_now`), filled in when the window takes
//!     it. The session goes on: a saved document's helper keeps running on the new version.
//! - **New document** (`create_document`): a session from the template (`new_doc`), its bytes, `create_office_for` on
//!   a worker, then the new file is opened as any file is (`begin`) and `settled` answers `Settled::Saved` under the
//!   NEW file's id, with the body `begin` gave. The session of the template is closed once its bytes are here.
//!
//! Not here: snapshots (w04-ui-recovery's). `Purpose::Snapshot` bytes are never asked.
//!
//! Must not: log a name, a cell or a byte.

#![cfg_attr(not(test), allow(dead_code))] // the editor's window reaches these through `ViewerSource` once it is wired

use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::app::viewer_edit_api::{EditRefused, NewCopy, SaveEnd};

use super::super::AtTheTop;
use super::super::change::{EARLIER_HELD, EARLIER_NOT_SENT, Stamp, goes_to, this_pc};
use super::*;
use crate::frames::viewers::source::{
    Beside, Conflict, Keep, NOT_SET_ASIDE, SaveOutcome, SavedAt, Settled, StillOpen, UnsentSave,
};

/// What a save is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum How {
    /// The document as the next version of the file, from the press's base.
    Save,
    /// Keep mine: from the version the file is at now.
    Mine,
    /// Keep both: a copy next to the file.
    Both,
    /// Keep theirs: the document as the draft on this PC, before the other version is opened.
    Theirs,
}

/// A save whose bytes have been asked of the session.
struct Pending {
    file_id: String,
    stamp: Stamp,
    base: i64,
    how: How,
    request: u64,
    /// This PC's clock (seconds) when the person pressed Save: a recovery blob kept after it may hold edits typed since.
    pressed_at: i64,
    /// The file is a document made here whose upload had not landed when it was opened (no version then): the save
    /// waits for that landing first.
    unlanded: bool,
    /// When the person pressed Save (for `office save: total_ms`).
    pressed: Instant,
}

/// A save answered "stored here, not sent yet": its recovery blob goes once the server has the version (w26, v5 bug 7:
/// a save confirmed later left Restore/Discard to be offered again).
struct Unconfirmed {
    file_id: String,
    /// The version the save was made from: a version past it that is not this opening's own is another's (conflict).
    base: i64,
    session: SessionGeneration,
    epoch: u64,
    pressed_at: i64,
    last_look: Instant,
}

/// A new document being made: its session, until the bytes are here.
struct Creating {
    view: OfficeView,
    folder: Option<String>,
    name: String,
    session: SessionGeneration,
    account: Option<String>,
    request: Option<u64>,
}

/// What the worker of a New document came to, for the session and the account it was started for.
struct Made {
    session: SessionGeneration,
    account: Option<String>,
    result: Result<String, EditRefused>,
    /// The document's own bytes: the new file opens on these, not on its copy on this PC (queued, maybe not on disk yet).
    bytes: Zeroizing<Vec<u8>>,
}

/// What the editor has on its way.
pub(super) struct Work {
    saving: Option<Pending>,
    /// The view's count of edits when the document was asked to be set aside for the other version
    /// ([`OfficeView::edits`]).
    aside: Option<u64>,
    creating: Option<Creating>,
    /// The revision of the document the save on its way was made from (the helper's, with its bytes): said to the
    /// window as `Settled::SavedRevision` just before the save's own answer.
    revision: Option<SavedAt>,
    /// The save's own answer, held back for one `settled` while its revision is said first.
    after_revision: Option<Settled>,
    made_tx: mpsc::Sender<Made>,
    made_rx: mpsc::Receiver<Made>,
    /// The latest save of an open file that was stored here and not sent yet (set by its worker).
    unconfirmed: Arc<Mutex<Option<Unconfirmed>>>,
    /// The bytes of the document just made, held for the window's own open of it (`Ui::open` asks the source to open
    /// the new file once more, after `Settled::Saved`): that open reads these, never the copy on this PC (queued, not
    /// on disk, or a placeholder on Windows: "Couldn't read the copy on this PC"). Taken by that open.
    pub(super) made_on: Option<MadeOn>,
    /// The documents New document made here, with the session they were made for. Such a file is this PC's own
    /// until its upload lands: it opens in the editor although the local state holds no version for it yet (w36,
    /// the owner's PC: the upload took minutes to land, and the new document came up read-only, also when reopened).
    pub(super) made_here: Vec<(String, SessionGeneration)>,
}

/// The document a New document made: the file, the session it was made for, its bytes.
pub(super) struct MadeOn {
    pub(super) file_id: String,
    pub(super) session: SessionGeneration,
    pub(super) bytes: Zeroizing<Vec<u8>>,
}

impl Work {
    /// A save waits for its bytes or its answer.
    pub(super) fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// The document is left: its save is not asked about under the opening that ends.
    pub(super) fn forget_unconfirmed(&self) {
        if let Ok(mut slot) = self.unconfirmed.lock() {
            *slot = None;
        }
    }

    /// The document was opened from the staged copy of a save that is waiting for its upload, and the opening `epoch`
    /// carries that save on: its landing is told to the window as the landing of a save made here is
    /// (`office_discard_when_landed`). A save made here holds what the drafts this PC kept before it held, and the editor
    /// is on the save, so those go now: the banner would offer an older state of the document it shows. A save another
    /// program made, or one it is not known of, holds nothing of them: they stay, now and at its landing.
    pub(super) fn note_unsent_save<E: ViewerEngine>(
        &self,
        engine: &E,
        file_id: &str,
        session: SessionGeneration,
        epoch: u64,
        staged: &StagedSave,
    ) {
        if staged.own {
            discard_blob_before(engine, session, file_id, staged.saved_at);
        }
        if let Ok(mut slot) = self.unconfirmed.lock() {
            *slot = Some(Unconfirmed {
                file_id: file_id.to_string(),
                base: staged.base,
                session,
                epoch,
                // Nothing is kept before 0, so the landing of another program's save drops no draft.
                pressed_at: if staged.own { staged.saved_at } else { 0 },
                last_look: Instant::now(),
            });
        }
    }
}

impl Default for Work {
    fn default() -> Self {
        let (made_tx, made_rx) = mpsc::channel();
        Work {
            saving: None,
            aside: None,
            creating: None,
            revision: None,
            after_revision: None,
            made_tx,
            made_rx,
            unconfirmed: Arc::default(),
            made_on: None,
            made_here: Vec::new(),
        }
    }
}

/// How long the save of a document made here waits for that document's upload to land; also how long the save of a
/// received file waits for the upload of the new file it made.
pub(in crate::engine_host::viewer) const SAVE_LAND_WAIT: Duration = Duration::from_secs(20);
const LAND_POLL: Duration = Duration::from_millis(100);

/// The save of a document made here whose own upload has not landed yet: nothing is stored, the edit stays open.
pub(super) const NEW_NOT_SENT: &str = "Not saved yet: your new document is still being sent to Beebeeb. \
     Your edit stays open: save again in a moment.";

/// A new file is only queued when `create_office` answers: the local state holds no version for it (0) until its
/// upload lands (w24, the Windows test machine). A worker's: bounded by `wait`, and it ends at once when the version cannot be read
/// or the file is one that is not sent.
pub(in crate::engine_host::viewer) fn wait_until_landed<E: ViewerEngine>(
    engine: &E,
    session: SessionGeneration,
    file_id: &str,
    wait: Duration,
) {
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        match engine.edit_facts(session, file_id, 0) {
            Some(facts) if facts.version == 0 && !facts.only_here => std::thread::sleep(LAND_POLL),
            _ => return,
        }
    }
}

/// This PC's clock, in seconds since 1970 (what a recovery blob's time is).
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Drop `file_id`'s recovery blob, but only one kept before `pressed_at`: a blob kept after the person pressed Save may
/// hold what was typed since, and that is not in the version the server confirmed. `true`: it went.
fn discard_blob_before<E: ViewerEngine>(
    engine: &E,
    session: SessionGeneration,
    file_id: &str,
    pressed_at: i64,
) -> bool {
    let older = engine.recovery_list(session).is_ok_and(|all| {
        all.iter()
            .any(|entry| entry.file_id == file_id && entry.saved_at < pressed_at)
    });
    older && engine.recovery_discard(session, file_id).is_ok()
}

/// A save on its way to Beebeeb: once it landed past `from`, the draft kept before `pressed_at` goes, also when the
/// document was closed meanwhile (the window's own look runs only while it is open). Ends at that landing, when the
/// session moves on, and after a minute; until then the draft stays.
fn discard_blob_once_landed<E: ViewerEngine>(
    engine: Arc<E>,
    session: SessionGeneration,
    file_id: String,
    epoch: u64,
    from: i64,
    pressed_at: i64,
) {
    const LOOK: Duration = Duration::from_millis(500);
    const LOOKS: u32 = 120;
    let looks = move || {
        for _ in 0..LOOKS {
            std::thread::sleep(LOOK);
            if !(engine.has_session() && engine.session_turn() == session) {
                return;
            }
            if engine
                .save_landed(session, &file_id, epoch)
                .is_some_and(|version| version > from)
            {
                discard_blob_before(&*engine, session, &file_id, pressed_at);
                return;
            }
        }
    };
    // A thread that does not start: the draft stays.
    let _ = std::thread::Builder::new().name("viewer-landed".into()).spawn(looks);
}

/// "09:41", this PC's clock.
fn hhmm() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

/// The body of a save's answer until the window takes it (`office_fill` puts the document's own there): nothing
/// of the document.
fn placeholder() -> Body {
    Body::OfficeState(StateBody::new(ViewState::Opening, false))
}

/// What a new file with the document is to the window.
fn new_file(copy: NewCopy, at: String) -> Settled {
    Settled::Saved {
        id: copy.id,
        name: copy.name,
        body: placeholder(),
        // A copy that is not sent has no version.
        version: u32::from(!copy.only_here),
        at,
        only_here: copy.only_here,
    }
}

/// What a save came to, as `settle_save` words a text's: the answer and the version the view then holds.
fn settle(saved: Result<SaveEnd, EditRefused>, id: &str, name: &str) -> (Settled, Option<i64>) {
    match saved {
        Ok(SaveEnd::Saved { version }) => (
            Settled::Saved {
                id: id.to_string(),
                name: name.to_string(),
                body: placeholder(),
                version: u32::try_from(version).unwrap_or(0),
                at: hhmm(),
                only_here: false,
            },
            Some(version),
        ),
        // mac-254: durable here, uploading in the background: the same answer as stored-for-later; the draft stays until
        // the landing (`office_discard_when_landed`).
        Ok(SaveEnd::Queued { base }) => (
            Settled::Queued {
                body: placeholder(),
                version: u32::try_from(base).unwrap_or(0),
            },
            Some(base),
        ),
        // mac-263: online, uploading now: said as uploading, never as the offline words.
        Ok(SaveEnd::Uploading { base }) => (
            Settled::Uploading {
                body: placeholder(),
                version: u32::try_from(base).unwrap_or(0),
            },
            Some(base),
        ),
        Ok(SaveEnd::OnlyHere { base }) => (
            Settled::OnlyHere {
                body: placeholder(),
                version: u32::try_from(base).unwrap_or(0),
            },
            Some(base),
        ),
        Ok(SaveEnd::Conflict { theirs, refused }) => (
            Settled::Conflict(Conflict {
                from: String::new(),
                at: hhmm(),
                version: u32::try_from(theirs).unwrap_or(0),
                refused,
            }),
            None,
        ),
        Err(EditRefused::EarlierChangeNotSent) => (Settled::Refused(EARLIER_NOT_SENT.to_string()), None),
        Err(EditRefused::EarlierChangeHeld) => (Settled::Refused(EARLIER_HELD.to_string()), None),
        Err(_) => (Settled::Failed, None),
    }
}

/// The upload of the save the document was opened from has settled (landed, or met a newer version): it is no longer a
/// save waiting for its upload.
fn forget_unsent(shown: &mut Option<super::glue::Shown>, file_id: &str) {
    if let Some(shown) = shown.as_mut().filter(|shown| shown.file_id == file_id) {
        shown.staged = None;
    }
}

/// The workers that take saves the person dropped out of the queue.
static DROPPING: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// How long a quit or a sign-out waits for them, in all.
const DROP_WAIT: Duration = Duration::from_secs(3);

/// Wait, bounded, until the saves the person dropped are out of the queue: before the process or the session ends. One
/// that is not done by then stays listed in Sync history.
pub(crate) fn wait_for_dropped_saves() {
    let workers = std::mem::take(&mut *DROPPING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    let deadline = Instant::now() + DROP_WAIT;
    while workers.iter().any(|worker| !worker.is_finished()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl<E: ViewerEngine> EngineViewerSource<E> {
    /// The saves `refused` of the opening `epoch` of `file_id` (the person was asked about them) leave the queue, on a
    /// worker (the state database may be busy). A drop that fails leaves them listed in Sync history.
    fn drop_refused(&self, file_id: &str, epoch: u64, refused: Vec<String>) {
        if refused.is_empty() {
            return;
        }
        let (engine, session, id) = (self.engine.clone(), self.engine.session_turn(), file_id.to_string());
        let started = std::thread::Builder::new().name("viewer-discard".into()).spawn(move || {
            if engine.discard_saves(session, &id, epoch, &refused).is_err() {
                tracing::warn!("viewer save: an earlier save could not be retired; it stays listed");
            }
            engine.wake();
        });
        match started {
            Ok(worker) => {
                let mut workers = DROPPING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                workers.retain(|worker| !worker.is_finished());
                workers.push(worker);
            }
            Err(_) => tracing::warn!("viewer save: an earlier save could not be retired; it stays listed"),
        }
    }

    /// [`Self::drop_refused`] for the opening of `file_id` that is open now.
    pub(in crate::engine_host::viewer) fn drop_refused_of_open(&self, file_id: &str) {
        if let Some(opening) = self.open.as_ref().filter(|opening| opening.file_id == file_id) {
            self.drop_refused(file_id, opening.epoch, opening.refused.clone());
        }
    }

    pub(in crate::engine_host::viewer) fn office_can_edit(&self, file_id: &str) -> bool {
        self.office_view(file_id).is_some_and(OfficeView::can_edit)
    }

    pub(in crate::engine_host::viewer) fn office_guarded(
        &self,
        file_id: &str,
    ) -> Vec<beebeeb_office_protocol::office::DroppedPart> {
        self.office_view(file_id).map(OfficeView::guarded).unwrap_or_default()
    }

    /// The system's app for the open Office file's type, by name: asked off the window's thread once per type and
    /// held (`open_with_apps::default_app_name`); the window is woken when it is known.
    pub(in crate::engine_host::viewer) fn office_default_app(&self, file_id: &str) -> Option<String> {
        let ext = match self.office_view(file_id)?.kind {
            OfficeKind::Docx => ".docx",
            OfficeKind::Doc => ".doc",
            OfficeKind::Xlsx => ".xlsx",
            OfficeKind::Xls => ".xls",
            OfficeKind::Pptx => ".pptx",
            OfficeKind::Ppt => ".ppt",
        };
        let waker = self.engine.clone();
        crate::engine_host::open_with_apps::default_app_name(ext, move || waker.wake())
    }

    pub(in crate::engine_host::viewer) fn office_edit(&mut self, file_id: &str, op: EditOp) -> bool {
        self.office_view_mut(file_id).is_some_and(|view| view.edit(op))
    }

    pub(in crate::engine_host::viewer) fn office_hit(
        &mut self,
        file_id: &str,
        page: u32,
        x_pt: f32,
        y_pt: f32,
        mode: HitMode,
    ) -> bool {
        self.office_view_mut(file_id)
            .is_some_and(|view| view.hit(page, x_pt, y_pt, mode))
    }

    pub(in crate::engine_host::viewer) fn office_copy(&mut self, file_id: &str) -> bool {
        self.office_view_mut(file_id).is_some_and(OfficeView::copy)
    }

    pub(in crate::engine_host::viewer) fn office_layouts(&mut self, file_id: &str) -> bool {
        self.office_view_mut(file_id).is_some_and(OfficeView::layouts)
    }

    pub(in crate::engine_host::viewer) fn office_insert_image(
        &mut self,
        file_id: &str,
        bytes: Zeroizing<Vec<u8>>,
        png: bool,
    ) -> bool {
        self.office_view_mut(file_id)
            .is_some_and(|view| view.insert_image(bytes, png))
    }

    pub(in crate::engine_host::viewer) fn office_poll_edit(&mut self, file_id: &str) -> Option<EditAnswer> {
        self.office_view_mut(file_id)?.next_answer()
    }

    // -----------------------------------------------------------------------------------------------------------
    // Save
    // -----------------------------------------------------------------------------------------------------------

    pub(in crate::engine_host::viewer) fn office_save_document(&mut self, file_id: &str, base: u32) -> SaveOutcome {
        self.office_ask_save(file_id, i64::from(base), How::Save)
    }

    pub(in crate::engine_host::viewer) fn office_resolve_document(&mut self, file_id: &str, keep: Keep) -> SaveOutcome {
        match keep {
            // The document is kept as the draft first; the other version opens once it is
            // ([`Self::office_open_theirs`]).
            Keep::Theirs => {
                let Some(view) = self.office_view(file_id) else {
                    return SaveOutcome::Failed;
                };
                // Never written over an older draft that still waits for its answer.
                if view.offer_waits() {
                    return SaveOutcome::Failed;
                }
                let edits = view.edits();
                let outcome = self.office_ask_save(file_id, 0, How::Theirs);
                if matches!(outcome, SaveOutcome::Working) {
                    self.office.work.aside = Some(edits);
                }
                outcome
            }
            Keep::Mine => self.office_ask_save(file_id, 0, How::Mine),
            Keep::Both => self.office_ask_save(file_id, 0, How::Both),
        }
    }

    /// The document is on this PC as its draft ([`Settled::SetAside`]): the file as Beebeeb has it is opened again, which
    /// ends the editing session, and the refused saves the person was asked about go. The draft stays.
    pub(in crate::engine_host::viewer) fn office_open_theirs(&mut self, file_id: &str) -> Result<OpenFile, StillOpen> {
        let asked = self.office.work.aside.take();
        let now = self.office_view(file_id).map(OfficeView::edits);
        if asked.is_none() || asked != now {
            return Err(StillOpen::TypedSince);
        }
        // Named before the new opening takes its place: the saves the person was asked about are this one's.
        let dropped = self
            .open
            .as_ref()
            .filter(|opening| opening.file_id == file_id)
            .map(|opening| (opening.epoch, opening.refused.clone()));
        // A refusal comes before anything that is open ends.
        let file = self.begin(file_id).map_err(|_| StillOpen::NotNow)?;
        // Only once the file is open again. A drop that fails leaves the save listed in Sync history.
        if let Some((epoch, refused)) = dropped {
            self.drop_refused(file_id, epoch, refused);
        }
        Ok(file)
    }

    /// The press: the stamp and the base now, the session asked for the document's bytes. `Working`: they come on a
    /// later poll (`office_pump_save`).
    fn office_ask_save(&mut self, file_id: &str, base: i64, how: How) -> SaveOutcome {
        // A document made here is saved although it had no version when it was opened: its save waits for its upload.
        let facts = self.change_facts().map(|(opening, facts)| (opening.session, facts));
        let unlanded = facts.is_some_and(|(session, facts)| {
            facts.version == 0 && (facts.only_here || self.office_made_here(file_id, session))
        });
        // An editor that is open is saved also when the account may only look at the file by now: the engine says so, and
        // the save becomes a new file.
        let editing = self.office_can_edit(file_id);
        let writable =
            facts.is_some_and(|(_, facts)| (facts.can_write || editing) && (facts.version > 0 || unlanded));
        // A draft on this PC is no write to the file.
        let Some(stamp) = self.stamp_of(file_id).filter(|_| writable || how == How::Theirs) else {
            return SaveOutcome::Failed;
        };
        let base = match (how, self.office.shown.as_ref()) {
            // Never from before the version it was opened from: the window knows none yet of a document made here.
            (How::Save, Some(shown)) if shown.file_id == file_id => {
                shown.restored_base.unwrap_or(base.max(shown.base))
            }
            _ => base,
        };
        let work = &self.office.work;
        if self.changes.busy || work.saving.is_some() || work.creating.is_some() {
            return SaveOutcome::Failed;
        }
        let Some(request) = self.office_view_mut(file_id).and_then(|view| view.save(Purpose::Save)) else {
            return SaveOutcome::Failed;
        };
        self.office.work.saving = Some(Pending {
            file_id: file_id.to_string(),
            stamp,
            base,
            how,
            request,
            pressed_at: unix_now(),
            unlanded,
            pressed: Instant::now(),
        });
        // The file is not opened again while its save is on its way (`begin`), and the window says so (`saving`).
        self.changes.busy = true;
        SaveOutcome::Working
    }

    /// A save stored here and not sent yet: once ITS upload has landed (the engine says the version its own write
    /// became), its recovery blob goes and the window is told that version. Looked at once a second, on the window's
    /// poll, and not while a save is being made (the newer save's answer is the window's next word, and the version
    /// the file is at meanwhile may be an earlier save's).
    fn office_discard_when_landed(&mut self, file_id: &str) {
        let unconfirmed = self.office.work.unconfirmed.clone();
        let Ok(mut slot) = unconfirmed.lock() else {
            return;
        };
        let Some(waiting) = slot.as_mut().filter(|u| u.file_id == file_id) else {
            return;
        };
        if waiting.last_look.elapsed() < Duration::from_secs(1) {
            return;
        }
        if self.changes.busy || self.office.work.saving.is_some() {
            return;
        }
        waiting.last_look = Instant::now();
        // Locked, or no session: the save is asked about again once the window's opening is the session's.
        if !(self.engine.has_session() && self.engine.screen_open()) {
            return;
        }
        // mac-274: the screen lock moved the session on while this save waited for its upload. The window's opening is
        // rebound to the new turn (a new engine epoch, which took the earlier saves over: `carry_saves`), so the save is
        // asked about under it: a landing during the lock is this opening's own (no conflict with the person's own
        // save), and it is said as before.
        let turn = self.engine.session_turn();
        let Some(epoch) = self
            .open
            .as_ref()
            .filter(|opening| opening.file_id == file_id && opening.session == turn)
            .map(|opening| opening.epoch)
        else {
            *slot = None;
            return;
        };
        if waiting.session != turn {
            waiting.session = turn;
            waiting.epoch = epoch;
        } else if waiting.epoch != epoch {
            // Answered after its document was left: an earlier opening's, never asked about under this one.
            *slot = None;
            return;
        }
        let (session, pressed_at, base) = (turn, waiting.pressed_at, waiting.base);
        let Some(facts) = self.engine.edit_facts(session, file_id, epoch) else {
            drop(slot);
            self.office_ask_if_here(file_id, session, epoch, base, pressed_at);
            return;
        };
        if self.office.work.after_revision.is_some() {
            return;
        }
        // mac-263: the landing settles the window too, for the next `settled` (a landing is one answer at a time). The
        // version is the one THIS save's own upload became (the engine's record of its write), never the version the
        // file is at: while this save waits, that is the version of an earlier save of this opening, which is `own` too
        // (docx save 3 of 5 said "saved as version 3" while the server gave it 4).
        if let Some(version) = self
            .engine
            .save_landed(session, file_id, epoch)
            .filter(|version| *version > base)
        {
            discard_blob_before(&*self.engine, session, file_id, pressed_at);
            *slot = None;
            drop(slot);
            self.office.work.after_revision = Some(Settled::Landed {
                version: u32::try_from(version).unwrap_or(0),
            });
            forget_unsent(&mut self.office.shown, file_id);
            // A draft of another version that was restored while this save was on its way keeps its own version: its next
            // Save asks.
            if self.office.shown.as_ref().is_some_and(|shown| shown.restored_base.is_none()) {
                self.office_goes_on_from(file_id, version);
            }
        } else if !facts.own && facts.version > base {
            // The head moved past the base and is not this opening's own: the upload landed as a conflict.
            *slot = None;
            let refused = self.engine.waiting_save(session, file_id, epoch);
            self.office.work.after_revision = Some(Settled::Conflict(Conflict {
                from: String::new(),
                at: hhmm(),
                version: u32::try_from(facts.version).unwrap_or(0),
                refused,
            }));
            drop(slot);
            forget_unsent(&mut self.office.shown, file_id);
            // That save became no version: its words are unsaved again, and a fresh snapshot holds them.
            if let Some(view) = self.office_view_mut(file_id) {
                view.save_undone();
            }
        }
    }

    /// The facts of the file whose save waits were not read: a worker asks what became of that save. It landed, or the file
    /// is not here any more: that is said once. Neither is known: the look of a second later asks again. The window stays
    /// where it is and no draft goes for a file that is gone: the draft holds what was typed.
    fn office_ask_if_here(
        &mut self,
        file_id: &str,
        session: SessionGeneration,
        epoch: u64,
        base: i64,
        pressed_at: i64,
    ) {
        let (unconfirmed, id) = (self.office.work.unconfirmed.clone(), file_id.to_string());
        self.look(file_id, "viewer-not-here", move |engine| {
            // The save that was asked about is still the one that waits: it is over now. A newer one has its own answer.
            let over = || {
                let Ok(mut slot) = unconfirmed.lock() else {
                    return false;
                };
                let same = slot.as_ref().is_some_and(|waiting| {
                    waiting.file_id == id
                        && waiting.session == session
                        && waiting.epoch == epoch
                        && waiting.base == base
                        && waiting.pressed_at == pressed_at
                });
                if same {
                    *slot = None;
                }
                same
            };
            if let Some(version) = engine.save_landed(session, &id, epoch).filter(|version| *version > base) {
                if !over() {
                    return None;
                }
                discard_blob_before(engine, session, &id, pressed_at);
                return Some(Settled::Landed {
                    version: u32::try_from(version).unwrap_or(0),
                });
            }
            let gone = engine.not_here(session, &id)?;
            over().then_some(Settled::NotHere {
                copy: gone.copy.is_some(),
            })
        });
    }

    /// A save of the open document was stored from `version`, or landed as it: what is typed goes on from there, and
    /// the draft with it, which names that save while its upload has not landed. A restored draft's own version counts
    /// until then and no longer.
    fn office_goes_on_from(&mut self, file_id: &str, version: i64) {
        let Some(shown) = self.office.shown.as_mut().filter(|shown| shown.file_id == file_id) else {
            return;
        };
        shown.restored_base = None;
        shown.base = shown.base.max(version);
        let base = shown.base;
        let after = self.engine.unlanded_save(shown.session, file_id, shown.epoch);
        if let Some(view) = shown.view.as_mut() {
            view.went_on_from(base, after);
        }
    }

    /// The open document was read from a save that this PC keeps and has not sent yet, and the editor says so (the
    /// frame's `Ui::office_begin_edit`). `None`: it was not, or that save has settled.
    pub(in crate::engine_host::viewer) fn office_unsent_save(&self, file_id: &str) -> Option<UnsentSave> {
        self.office_view(file_id)?;
        if let Some(staged) = self.office.shown.as_ref()?.staged {
            return Some(UnsentSave {
                uploading: staged.uploading,
                only_here: staged.only_here,
            });
        }
        // Just made here, and opened on the bytes it was made of.
        let (_, facts) = self.change_facts().filter(|(opening, _)| opening.file_id == file_id)?;
        facts.only_here.then_some(UnsentSave {
            uploading: false,
            only_here: true,
        })
    }

    /// The save waiting for its bytes: the engine call starts when they are here, the save ends as not done when
    /// they never will be.
    pub(in crate::engine_host::viewer) fn office_pump_save(&mut self, file_id: &str) {
        self.office_discard_when_landed(file_id);
        let Some(pending) = self
            .office
            .work
            .saving
            .as_ref()
            .filter(|pending| pending.file_id == file_id)
        else {
            return;
        };
        let request = pending.request;
        let wait = match self
            .office
            .shown
            .as_mut()
            .filter(|shown| shown.file_id == file_id)
            .and_then(|shown| shown.view.as_mut())
        {
            Some(view) => view.save_wait(request),
            None => SaveWait::Failed,
        };
        match wait {
            SaveWait::Waiting => {}
            SaveWait::Failed => self.office_fail_save(),
            SaveWait::Done(bytes, revision, content) => {
                self.office.work.revision = Some(SavedAt { revision, content });
                self.office_start_save(bytes);
            }
        }
    }

    /// The save ends as not done, through the road of every answer (so the busy state ends where it always does).
    pub(in crate::engine_host::viewer) fn office_fail_save(&mut self) {
        let Some(pending) = self.office.work.saving.take() else {
            return;
        };
        let theirs = pending.how == How::Theirs;
        let failed = move |_: &E| {
            let settled = if theirs {
                Settled::Refused(NOT_SET_ASIDE.to_string())
            } else {
                Settled::Failed
            };
            (settled, None)
        };
        if !self.spawn(&pending.file_id, pending.stamp, failed) {
            self.changes.busy = false;
        }
    }

    fn office_start_save(&mut self, bytes: Zeroizing<Vec<u8>>) {
        let Some(pending) = self.office.work.saving.take() else {
            return;
        };
        let Pending {
            file_id,
            stamp,
            base,
            how,
            pressed_at,
            unlanded,
            pressed,
            ..
        } = pending;
        // Set aside for the other version: the draft on this PC, and nothing of the engine's saves.
        if how == How::Theirs {
            let aside = self
                .office_view_mut(&file_id)
                .and_then(|view| view.tap.as_ref())
                .map(|tap| tap.aside());
            let started = self.spawn(&file_id, stamp, move |_| {
                let kept = aside.is_some_and(|aside| aside(&bytes));
                let settled = if kept {
                    Settled::SetAside
                } else {
                    Settled::Refused(NOT_SET_ASIDE.to_string())
                };
                (settled, None)
            });
            if !started {
                self.changes.busy = false;
                self.refuse(&file_id, Settled::Refused(NOT_SET_ASIDE.to_string()));
            }
            return;
        }
        let serialize_ms = pressed.elapsed().as_millis() as u64;
        let unconfirmed = self.office.work.unconfirmed.clone();
        let shared = self.engine.clone();
        let beside = self.changes.beside_of_a_new_save();
        let (session, epoch, name, id) = (stamp.session, stamp.epoch, stamp.name.clone(), file_id.clone());
        let started = self.spawn(&file_id, stamp, move |engine| {
            // Nothing is written over a received file: its save is a new file next to it.
            let received = how == How::Save && engine.received(session, &id);
            let how = if received { How::Both } else { how };
            // The save answers once it is durable on this PC (`SaveEnd::Uploading`): its line is printed then, the
            // landing's (`office save: landed`) comes later from the engine. Numbers only.
            let settle = |saved: Result<SaveEnd, EditRefused>, id: &str, name: &str| {
                if matches!(saved, Ok(SaveEnd::Uploading { .. })) {
                    let (encrypt_ms, _) = beebeeb_engine::app::viewer_edit_api::last_save_timing();
                    let local_ms = pressed.elapsed().as_millis() as u64;
                    eprintln!(
                        "office save: total local_ms={local_ms} serialize_ms={serialize_ms} encrypt_ms={encrypt_ms} version=pending"
                    );
                    tracing::info!(local_ms, serialize_ms, encrypt_ms, "office save: stored on this computer");
                }
                settle(saved, id, name)
            };
            // The document is not here, or not the account's to change, any more: a new file in Files (or the next version
            // of the own file this session's saves already took these words into), which the window goes to.
            let in_files = || {
                let at = hhmm();
                let made = match engine.save_at_the_top(session, &id, &name, AtTheTop::Office(&bytes), &this_pc(), &at) {
                    Ok(copy) => new_file(copy, at),
                    Err(_) => Settled::Failed,
                };
                goes_to(engine, session, &made, Beside::NotYours, &beside);
                (made, None)
            };
            let save = |from: i64| match engine.save_office(session, &id, &bytes, from, epoch) {
                Err(EditRefused::Gone | EditRefused::ReadOnly) => in_files(),
                // The save failed while the engine already moved the change of this ended share to an own file: go on in
                // that file.
                Err(EditRefused::Failed)
                    if engine.not_here(session, &id).is_some_and(|gone| gone.copy.is_some()) =>
                {
                    in_files()
                }
                saved => settle(saved, &id, &name),
            };
            // The version this save is made from: what its landing is told apart by ([`Unconfirmed::base`]).
            let mut from = base;
            let end = match how {
                // A document made here, opened before its upload landed: saved from the version that upload became (a
                // new file's first, 1; a file already past it answers Conflict). Not landed in time: said, nothing stored.
                How::Save if unlanded => {
                    wait_until_landed(engine, session, &id, SAVE_LAND_WAIT);
                    match engine.edit_facts(session, &id, epoch) {
                        // Not sent by this version: there is no landing to wait for, and the save is stored with it.
                        Some(now) if now.only_here => {
                            from = now.version;
                            save(from)
                        }
                        Some(now) if now.version > 0 => {
                            from = base.max(1);
                            save(from)
                        }
                        Some(_) => (Settled::Refused(NEW_NOT_SENT.to_string()), None),
                        None if engine.not_here(session, &id).is_some() => in_files(),
                        None => (Settled::Failed, None),
                    }
                }
                How::Save => save(base),
                // Mine becomes the newest version: saved from the version the file is at now.
                How::Mine => match engine.edit_facts(session, &id, epoch) {
                    Some(now) => {
                        from = now.version;
                        save(from)
                    }
                    None if engine.not_here(session, &id).is_some() => in_files(),
                    None => (Settled::Failed, None),
                },
                // Never here: it went to the draft above.
                How::Theirs => (Settled::Failed, None),
                // Mine next to theirs, under this PC's name. The copy is another file: what the view holds of this one
                // does not move.
                How::Both => {
                    let at = hhmm();
                    match engine.save_office_copy(session, &id, &bytes, &this_pc(), &at, epoch) {
                        Ok(copy) => {
                            let elsewhere = copy.elsewhere;
                            let made = new_file(copy, at);
                            // Answered once the window can open the new file.
                            if elsewhere {
                                goes_to(engine, session, &made, Beside::NotYours, &beside);
                            } else if received {
                                goes_to(engine, session, &made, Beside::Received, &beside);
                            }
                            (made, None)
                        }
                        Err(EditRefused::Gone) => in_files(),
                        Err(_) => (Settled::Failed, None),
                    }
                }
            };
            match &end.0 {
                // Another file: this one's blob goes when the window moves to that one (it may have been typed in since).
                Settled::Saved { id: made, .. } if *made != id => {}
                // The server confirmed it: a recovery blob kept before the press is not needed any more. One kept after it
                // holds what was typed since.
                Settled::Saved { .. } => {
                    discard_blob_before(engine, session, &id, pressed_at);
                }
                // Stored here only: the blob stays until the version is known to be in Beebeeb
                // (`office_discard_when_landed`).
                Settled::Queued { .. } | Settled::Uploading { .. } | Settled::OnlyHere { .. } => {
                    // Nothing sends this one, so its landing is not waited for: the save on this PC holds the edit.
                    if matches!(end.0, Settled::OnlyHere { .. }) {
                        discard_blob_before(engine, session, &id, pressed_at);
                    }
                    if let Ok(mut slot) = unconfirmed.lock() {
                        *slot = Some(Unconfirmed {
                            file_id: id.clone(),
                            base: from,
                            session,
                            epoch,
                            pressed_at,
                            last_look: Instant::now(),
                        });
                    }
                    // Its landing is near: the blob goes then, also when the document is closed before it.
                    if matches!(end.0, Settled::Uploading { .. }) {
                        discard_blob_once_landed(shared, session, id.clone(), epoch, from, pressed_at);
                    }
                }
                _ => {}
            }
            end
        });
        if !started {
            self.changes.busy = false;
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // New document
    // -----------------------------------------------------------------------------------------------------------

    pub(in crate::engine_host::viewer) fn office_create(
        &mut self,
        folder: Option<&str>,
        name: &str,
        kind: EditKind,
        template: Template,
    ) -> bool {
        let work = &self.office.work;
        if !(self.office.edit_on && self.office.edits.allows(kind))
            || self.changes.busy
            || work.saving.is_some()
            || work.creating.is_some()
            || !self.engine.has_session()
        {
            return false;
        }
        let Some(helper) = (self.office.helper)() else {
            return false;
        };
        let waker = self.engine.clone();
        let wake: Wake = Arc::new(move || waker.wake());
        let scratch = self.engine.office_scratch(self.engine.session_turn());
        let view = (self.office.new_opener)(&helper, kind, template, wake, scratch);
        self.office.work.creating = Some(Creating {
            view,
            folder: folder.map(str::to_string),
            name: name.to_string(),
            session: self.engine.session_turn(),
            account: self.engine.account(),
            request: None,
        });
        self.changes.busy = true;
        true
    }

    /// The New document on its way: the template's session opens, its bytes are asked and, once here, a worker makes
    /// the file. `Some`: it ended.
    fn office_pump_create(&mut self) -> Option<Settled> {
        if let Ok(made) = self.office.work.made_rx.try_recv() {
            return Some(self.office_made(made));
        }
        let creating = self.office.work.creating.as_mut()?;
        let (engine, session, account) = (&self.engine, creating.session, creating.account.clone());
        if !(engine.has_session() && engine.session_turn() == session && engine.account() == account) {
            // Nothing was created yet: the session of the template goes (closed, wiped).
            self.office.work.creating = None;
            self.changes.busy = false;
            return Some(Settled::Failed);
        }
        creating.view.poll();
        enum Step {
            Wait,
            Fail,
            Go(Zeroizing<Vec<u8>>),
        }
        let step = match creating.request {
            None if creating.view.can_edit() => match creating.view.save(Purpose::Save) {
                Some(request) => {
                    creating.request = Some(request);
                    Step::Wait
                }
                None => Step::Fail,
            },
            None if creating.view.ended() => Step::Fail,
            None => Step::Wait,
            Some(request) => match creating.view.save_wait(request) {
                SaveWait::Waiting => Step::Wait,
                SaveWait::Failed => Step::Fail,
                SaveWait::Done(bytes, ..) => Step::Go(bytes),
            },
        };
        match step {
            Step::Wait => None,
            Step::Fail => {
                self.office.work.creating = None;
                self.changes.busy = false;
                Some(Settled::Failed)
            }
            Step::Go(bytes) => {
                // The template's session is over: its bytes are here.
                let creating = self.office.work.creating.take()?;
                let (engine, tx) = (self.engine.clone(), self.office.work.made_tx.clone());
                let started = std::thread::Builder::new()
                    .name("viewer-office-create".into())
                    .spawn(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            engine.create_office(
                                creating.session,
                                creating.folder.as_deref(),
                                &creating.name,
                                &bytes,
                            )
                        }))
                        .unwrap_or(Err(EditRefused::Failed));
                        let _ = tx.send(Made {
                            session: creating.session,
                            account: creating.account,
                            result,
                            bytes,
                        });
                        engine.wake();
                    });
                if started.is_err() {
                    log("viewer: could not start the worker for a new document");
                    self.changes.busy = false;
                    return Some(Settled::Failed);
                }
                None
            }
        }
    }

    /// `file_id` is a document New document made here, for `session`.
    pub(in crate::engine_host::viewer) fn office_made_here(&self, file_id: &str, session: SessionGeneration) -> bool {
        self.office
            .work
            .made_here
            .iter()
            .any(|(id, made_for)| id == file_id && *made_for == session)
    }

    /// The new file's reader (started by `begin`, on its copy on this PC) is replaced by the bytes just made: that
    /// copy can be queued and not on disk yet, which showed "Couldn't read the copy on this PC".
    fn office_open_on_made_bytes(&mut self, file_id: &str, session: SessionGeneration, bytes: Zeroizing<Vec<u8>>) {
        let Some(shown) = self.office.shown.as_mut().filter(|shown| shown.file_id == file_id) else {
            return;
        };
        if shown.inbox.is_none() || shown.session != session {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(Ok((session, bytes, None)));
        shown.inbox = Some(rx);
        self.engine.wake();
    }

    /// The worker of a New document ended: the file is opened as any file is, and answered under its own id.
    fn office_made(&mut self, made: Made) -> Settled {
        self.changes.busy = false;
        let current = self.engine.has_session()
            && self.engine.session_turn() == made.session
            && self.engine.account() == made.account;
        if !current {
            return Settled::Said("Your new document was made. Find it in Files.".to_string());
        }
        match made.result {
            Ok(id) => {
                self.office.work.made_here.push((id.clone(), made.session));
                let begun = self.begin(&id);
                match begun {
                    Ok(file) => {
                        // The window opens this file again (`Ui::open`): that open too is on these bytes.
                        self.office.work.made_on = Some(MadeOn {
                            file_id: file.id.clone(),
                            session: made.session,
                            bytes: made.bytes.clone(),
                        });
                        self.office_open_on_made_bytes(&file.id, made.session, made.bytes);
                        Settled::Saved {
                            id: file.id,
                            name: file.name,
                            body: file.body,
                            version: file.version.max(1),
                            at: hhmm(),
                            only_here: false,
                        }
                    }
                    Err(_) => Settled::Said("Your new document was made, but it could not be opened here.".to_string()),
                }
            }
            Err(EditRefused::ReadOnly) => Settled::Refused(
                crate::frames::office::edit::new_document::refusal_words(
                    crate::frames::files::source::ActionError::Protected,
                ),
            ),
            Err(EditRefused::NameTaken) => Settled::Refused(
                crate::frames::office::edit::new_document::refusal_words(
                    crate::frames::files::source::ActionError::NameTaken,
                ),
            ),
            Err(EditRefused::NoRoom) => Settled::Refused(
                crate::frames::office::edit::new_document::refusal_words(
                    crate::frames::files::source::ActionError::NoRoom,
                ),
            ),
            Err(EditRefused::TooLarge) => Settled::Refused(
                crate::frames::office::edit::new_document::refusal_words(
                    crate::frames::files::source::ActionError::TooLarge,
                ),
            ),
            Err(_) => Settled::Failed,
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // What settled
    // -----------------------------------------------------------------------------------------------------------

    /// The answer of a change or a New document. A save's answer carries the document as it is on screen.
    pub(in crate::engine_host::viewer) fn office_settled(&mut self, file_id: &str) -> Option<Settled> {
        if let Some(settled) = self.office_pump_create() {
            return Some(settled);
        }
        if let Some(settled) = self.office.work.after_revision.take() {
            return Some(self.office_fill(file_id, settled));
        }
        let settled = self.take_settled(file_id)?;
        // What became of the save that waited, asked by a look: no answer of a save that is on its way now, whose revision
        // stays with it.
        if matches!(settled, Settled::NotHere { .. } | Settled::Landed { .. }) {
            forget_unsent(&mut self.office.shown, file_id);
            // Nothing but the window holds those words: a fresh draft does too.
            if matches!(settled, Settled::NotHere { copy: false })
                && let Some(view) = self.office_view_mut(file_id)
            {
                view.save_undone();
            }
            return Some(settled);
        }
        // A save that landed (or is stored here to be sent) says first which revision it holds: what was typed after
        // the bytes were taken stays unsaved in the window.
        let landed = matches!(
            settled,
            Settled::Saved { .. } | Settled::Queued { .. } | Settled::Uploading { .. } | Settled::OnlyHere { .. }
        );
        let revision = self.office.work.revision.take();
        // The answer of a save whose bytes the view handed over: only now may its recovery draft go (review #515).
        let copied = matches!(&settled, Settled::Saved { id, .. } if id != file_id);
        if let Some(saved) = revision.as_ref().filter(|_| !copied) {
            let answer = match settled {
                Settled::Saved { .. } | Settled::OnlyHere { .. } => SaveAnswer::Landed,
                Settled::Queued { .. } | Settled::Uploading { .. } => SaveAnswer::Queued,
                _ => SaveAnswer::NotLanded,
            };
            if let Some(view) = self.office_view_mut(file_id) {
                view.save_answered(saved.content, answer);
            }
        }
        // What is typed from here on goes on from the version this save was stored from, or became.
        let goes_on_from = match &settled {
            Settled::Queued { version, .. }
            | Settled::Uploading { version, .. }
            | Settled::OnlyHere { version, .. } => Some(*version),
            Settled::Saved { id, version, .. } if id == file_id => Some(*version),
            _ => None,
        };
        if let Some(version) = goes_on_from {
            self.office_goes_on_from(file_id, i64::from(version));
        }
        match revision {
            Some(revision) if landed => {
                self.office.work.after_revision = Some(settled);
                Some(Settled::SavedRevision(revision))
            }
            _ => Some(self.office_fill(file_id, settled)),
        }
    }

    /// A save of the open Office file answers with the body it holds: the placeholder of the worker is replaced.
    fn office_fill(&self, file_id: &str, settled: Settled) -> Settled {
        let Some(view) = self
            .office
            .shown
            .as_ref()
            .filter(|shown| shown.file_id == file_id)
            .and_then(|shown| shown.view.as_ref())
        else {
            return settled;
        };
        match settled {
            Settled::Saved {
                id,
                name,
                body: Body::OfficeState(_),
                version,
                at,
                only_here,
            } => Settled::Saved {
                id,
                name,
                body: view.body_now(),
                version,
                at,
                only_here,
            },
            Settled::Queued {
                body: Body::OfficeState(_),
                version,
            } => Settled::Queued {
                body: view.body_now(),
                version,
            },
            Settled::Uploading {
                body: Body::OfficeState(_),
                version,
            } => Settled::Uploading {
                body: view.body_now(),
                version,
            },
            Settled::OnlyHere {
                body: Body::OfficeState(_),
                version,
            } => Settled::OnlyHere {
                body: view.body_now(),
                version,
            },
            other => other,
        }
    }
}

#[cfg(test)]
#[path = "edit_window_tests.rs"]
mod window_tests;
