//! The source's Office arm: the route in `begin` (a writable .docx / .xlsx / .pptx goes to an editing session, the
//! rest to the viewer), the read on a worker, the renderer started with the bytes, the session rule. Child of
//! `viewer_office.rs`.

use super::*;
use crate::engine_host::office_host::{EditKind, Template};
use beebeeb_engine::app::office_scratch::ScratchStore;

/// The read's one answer: the decrypted bytes, the session they were read for and, when they are the staged copy of a
/// save that is waiting for its upload, that save (the file was saved here and Beebeeb has not got it yet).
type Read = Result<(SessionGeneration, Zeroizing<Vec<u8>>, Option<StagedSave>), OpenFileError>;

/// Starts a renderer for the bytes (the app's: [`OfficeView::open`]; a test's fake).
pub(crate) type Opener = Box<dyn Fn(&Path, OfficeKind, Zeroizing<Vec<u8>>, Wake) -> OfficeView + Send>;

/// Starts an editing session on the bytes (the app's: [`OfficeView::open_edit`]; a test's fake).
pub(crate) type EditOpener =
    Box<dyn Fn(&Path, EditKind, Zeroizing<Vec<u8>>, Wake, Option<ScratchStore>) -> OfficeView + Send>;

/// Starts a new document from a template (the app's: [`OfficeView::new_doc`]; a test's fake).
pub(crate) type NewOpener = Box<dyn Fn(&Path, EditKind, Template, Wake, Option<ScratchStore>) -> OfficeView + Send>;

/// On a Mac: asks the sandbox to start the helper at this path. `Err`: the sandbox's own fixed text, never a path.
#[cfg(target_os = "macos")]
pub(crate) type MacSandbox = Box<dyn Fn(&Path) -> Result<(), String> + Send>;

/// The app's [`MacSandbox`]: whether the sandbox crate can start a confined helper here, asked WITHOUT starting one
/// (dm-84). RC15 asked by starting the helper and ending it at once: launchd then holds back the next start of a
/// service whose process ran for less than 10 s, so the document's own start right after it waited past its bound and
/// was refused ("not confined (no handshake)", 10 s after "the service is used", on both first opens). A start the
/// sandbox refuses for the document itself shows the file in Quick Look ([`EngineViewerSource::mac_start_failed`]).
#[cfg(all(target_os = "macos", not(test)))]
fn mac_sandbox_starts(_helper: &Path) -> Result<(), String> {
    use beebeeb_office_sandbox::{Limits, Sandbox};
    Sandbox::new(Limits::default())
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Which types open in the editor when the file may be changed. The rest open in the viewer, as before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EditShips {
    pub(crate) docx: bool,
    pub(crate) xlsx: bool,
    /// Slides edit only in a helper built with desktop-office's `edit-slides` (MPL-2.0, accepted 2026-11-18, and the
    /// helper's build turns it on): a helper without it answers `Unsupported`, which would show "No preview".
    pub(crate) pptx: bool,
}

impl EditShips {
    pub(crate) const SHIPPED: EditShips = EditShips {
        docx: true,
        xlsx: true,
        pptx: true,
    };

    pub(super) fn allows(self, kind: EditKind) -> bool {
        match kind {
            EditKind::Docx => self.docx,
            EditKind::Xlsx => self.xlsx,
            EditKind::Pptx => self.pptx,
        }
    }
}

/// The source's Office part: the switches, how a renderer starts, and the Office file open now.
pub(crate) struct Office {
    /// `OFFICE_VIEWER_ON` and `OFFICE_SHIPS` (a test turns them on for its own source only).
    pub(crate) on: bool,
    pub(crate) ships: OfficeShips,
    /// A file the account may change opens in the editor, where the sandbox exists (`office_sandbox_here`; a test
    /// turns it on for its own source only, like `on`).
    pub(crate) edit_on: bool,
    pub(crate) edits: EditShips,
    /// Where the helper is (`office_host::helper_exe`).
    pub(crate) helper: fn() -> Option<PathBuf>,
    /// On a Mac: whether the sandbox starts the helper (the app's: [`mac_sandbox_starts`]; a test's fake). Asked once
    /// for this source, at the first Office file opened with the helper beside the app.
    #[cfg(target_os = "macos")]
    pub(crate) mac_sandbox: MacSandbox,
    /// What `mac_sandbox` said. `None`: not asked yet.
    #[cfg(target_os = "macos")]
    pub(super) mac_sandbox_said: Option<bool>,
    /// How many times the refusal was written to the log (once, however many files are opened).
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) mac_refusals_logged: usize,
    pub(crate) opener: Opener,
    pub(crate) edit_opener: EditOpener,
    pub(crate) new_opener: NewOpener,
    pub(super) shown: Option<Shown>,
    /// What the editor's saves and New document have on their way (`edit.rs`).
    pub(super) work: edit::Work,
}

impl Default for Office {
    fn default() -> Self {
        Office {
            on: OFFICE_VIEWER_ON,
            ships: OFFICE_SHIPS,
            // On a Mac too (dm-79, dm-80): the helper's route is reached there only after the sandbox started it
            // (`office_begin`'s macOS arm), so a writable document then opens in the editor, as on Windows.
            edit_on: super::super::office_sandbox_here(),
            edits: EditShips::SHIPPED,
            helper: office_host::helper_exe,
            // The tests' sources never start a process: theirs says yes, and a test of the route sets its own.
            #[cfg(all(target_os = "macos", not(test)))]
            mac_sandbox: Box::new(mac_sandbox_starts),
            #[cfg(all(target_os = "macos", test))]
            mac_sandbox: Box::new(|_| Ok(())),
            #[cfg(target_os = "macos")]
            mac_sandbox_said: None,
            #[cfg(all(test, target_os = "macos"))]
            mac_refusals_logged: 0,
            opener: Box::new(OfficeView::open),
            edit_opener: Box::new(OfficeView::open_edit),
            new_opener: Box::new(OfficeView::new_doc),
            shown: None,
            work: edit::Work::default(),
        }
    }
}

/// The Office file open now, and the session it was opened for.
pub(super) struct Shown {
    pub(super) file_id: String,
    kind: OfficeKind,
    pub(super) kept: bool,
    pub(super) session: SessionGeneration,
    pub(super) account: Option<String>,
    pub(super) helper: PathBuf,
    cancel: Arc<AtomicBool>,
    /// What it opens as: an editing session (the account may change the file), or the viewer (`None`).
    pub(super) edit: Option<EditKind>,
    /// The engine's opening of the file this was opened under (`Opening::epoch`).
    pub(super) epoch: u64,
    /// Set when the bytes came: they are the staged copy of a save that waits for its upload (`viewer_staged`).
    pub(super) staged: Option<StagedSave>,
    /// The version what is typed goes on from (the recovery blob's base): the one the editor's file was opened from, then
    /// the one its latest save was stored from or became.
    pub(super) base: i64,
    /// Set by a restore of a blob edited from another version: the next Save is sent from it. Gone once a save was stored.
    pub(super) restored_base: Option<i64>,
    /// The read's answer, while it is on its way.
    pub(super) inbox: Option<mpsc::Receiver<Read>>,
    pub(super) view: Option<OfficeView>,
    pub(super) ended: bool,
    /// The turn of the screen lock this document is held across (`viewer_lock.rs`, item 7b): the renderer, the pictures and
    /// the editor's state stay as they are while the screen is locked, and are stamped for the session when the SAME
    /// lock opens.
    pub(super) kept_at: Option<SessionGeneration>,
    /// On a Mac: the document opened (a page, a sheet or a slide came). Until then a stop is a start that failed, and
    /// Quick Look shows the file (dm-84).
    #[cfg(target_os = "macos")]
    pub(super) mac_opened: bool,
}

impl Shown {
    /// Nothing of this opening stays: the read is cancelled (bytes on their way are wiped when dropped), the renderer
    /// ends, every picture and the body's text go.
    fn end(&mut self, why: CloseWhy) {
        self.cancel.store(true, Ordering::SeqCst);
        self.inbox = None;
        if let Some(mut view) = self.view.take() {
            view.close(why);
        }
        self.ended = true;
    }
}

impl<E: ViewerEngine> EngineViewerSource<E> {
    /// Item 7b: whether the screen lock holds this Office file as it is (the renderer is up and it is the same account).
    /// `None`: another file is open here, the generic rule asks.
    pub(in crate::engine_host::viewer) fn office_kept_across_screen_lock(&self, file_id: &str) -> Option<bool> {
        let shown = self.office.shown.as_ref().filter(|shown| shown.file_id == file_id)?;
        Some(
            !shown.ended
                && shown.view.is_some()
                && self.lock_holds(shown.kept_at)
                && self.engine.account() == shown.account,
        )
    }

    /// Item 7b: the poll's look at an Office document whose session moved on at a lock of the screen. While the screen
    /// is locked the renderer stays up with the editor's state in it (typed text, selection, undo, zoom, scroll are
    /// the document's and the window's, none of them dropped), the pictures stay, nothing is polled and nothing is
    /// handed to the window, which draws the lock screen. When the SAME lock opens (its turn, no closed vault, no
    /// sign-out in between) the document is stamped for the session now: its recovery blobs, the engine's opening of
    /// the file and the version facts. A save that was waiting for the editor's bytes ends as not done, as before
    /// (its turn is gone), and is said so.
    pub(in crate::engine_host::viewer) fn office_across_screen_lock(
        &mut self,
        file_id: &str,
    ) -> super::super::lock::Across {
        use super::super::lock::Across;
        let engine = self.engine.clone();
        let locked = engine.screen_locked();
        let Some(shown) = self
            .office
            .shown
            .as_mut()
            .filter(|shown| shown.file_id == file_id && !shown.ended)
        else {
            return Across::Not;
        };
        // The common case, every frame: no lock, none held.
        if !locked && shown.kept_at.is_none() {
            return Across::Not;
        }
        let same_account = engine.has_session() && engine.account() == shown.account;
        if !(same_account && shown.view.is_some()) {
            shown.kept_at = None;
            return Across::Not;
        }
        if locked {
            let first = shown.kept_at.is_none();
            shown.kept_at = Some(engine.session_turn());
            if first {
                crate::engine_host::lock_log::kept_open_file();
                // A save that waited for the editor's bytes cannot get them under a turn that is gone.
                self.office_fail_save();
            }
            return Across::Covered;
        }
        let Some(turn) = shown.kept_at.take() else {
            return Across::Not;
        };
        if !(engine.screen_open() && engine.session_turn() == turn) {
            return Across::Not;
        }
        shown.session = turn;
        if let Some(view) = shown.view.as_mut() {
            view.rebind_session(turn);
        }
        // A document made here stays one: its saves wait behind its upload.
        for (id, made_for) in &mut self.office.work.made_here {
            if id.as_str() == file_id {
                *made_for = turn;
            }
        }
        // The engine's opening of the file (the saves and the version facts) is the session's now.
        if let Some(opening) = self.open.as_mut().filter(|opening| opening.file_id == file_id) {
            let epoch = engine.begin_opening(turn, file_id);
            opening.session = turn;
            // The editor keeps the document and what was typed: the refused saves before the lock are still its own.
            engine.carry_saves(file_id, opening.epoch, epoch);
            opening.epoch = epoch;
            shown.epoch = epoch;
            if let Some(edit) = engine.edit_facts(turn, file_id, epoch) {
                opening.edit = Some(edit);
            }
            self.changes.openings += 1;
            opening.serial = self.changes.openings;
        }
        crate::engine_host::lock_log::back_as_it_was();
        Across::Back
    }

    /// Where an Office file goes, under this source's switches. `None`: not an Office file, or the viewer is off.
    pub(in crate::engine_host::viewer) fn office_route(&self, name: &str) -> Option<OfficeRoute> {
        kinds::office_route_with(name, self.office.on, self.office.ships)
    }

    /// `begin`'s Office arm: the body shown now. The read starts on a worker only for a type that ships, within the
    /// limit, with the helper installed; it shares the opening's cancel.
    pub(in crate::engine_host::viewer) fn office_begin(
        &mut self,
        route: OfficeRoute,
        opening: &Opening,
        facts: &OpenFileFacts,
        recorded: Recorded,
    ) -> Body {
        self.office_left();
        let kept = facts.on_this_pc.is_some() && self.engine.is_syncing();
        let state = |state| Body::OfficeState(StateBody::new(state, kept));
        // On a Mac the helper is in the bundle (dm-80) and runs only inside the sandbox (dm-79). While that sandbox
        // starts it, the file goes the helper's way below, as on Windows. Without the helper, or when the sandbox
        // refused the start (said once in the log), Quick Look previews the document, in its own service: before the
        // route's own answers, so a type the viewer does not ship (.ppt) is shown too. A type Quick Look does not
        // show gets the page with the other apps, never a helper that cannot start.
        #[cfg(target_os = "macos")]
        {
            let helper = (self.office.helper)();
            if !helper.as_deref().is_some_and(|helper| self.mac_helper_starts(helper)) {
                if let Some(body) =
                    self.mac_begin(opening.session, opening.account.clone(), &opening.file_id, &facts.name)
                {
                    return body;
                }
                if helper.is_some() {
                    return helper_missing(kept);
                }
            }
        }
        let kind = match route {
            OfficeRoute::Shows(kind) => kind,
            OfficeRoute::NoPreview(_) => return state(ViewState::NoPreview(Reason::UnsupportedType)),
        };
        // The contract's limit is the app's, before decrypting: nothing is read.
        if facts.size > check::MAX_INPUT_BYTES {
            return state(ViewState::NoPreview(Reason::TooLarge));
        }
        let Some(helper) = (self.office.helper)() else {
            crate::office_log::helper_not_started("not installed beside the app", "");
            return helper_missing(kept);
        };
        // Writable .docx / .xlsx / .pptx go to an editing session; everything else (read-only, no write right, an older
        // format) to the viewer, as before. The version must have been read, as the text editor's.
        let edit = match kind {
            OfficeKind::Docx => Some(EditKind::Docx),
            OfficeKind::Xlsx => Some(EditKind::Xlsx),
            OfficeKind::Pptx => Some(EditKind::Pptx),
            OfficeKind::Doc | OfficeKind::Xls | OfficeKind::Ppt => None,
        }
        .filter(|edit| self.office.edit_on && self.office.edits.allows(*edit))
        // A document made here has no version until its upload lands, and is this PC's own until then: the editor too, also
        // after a new start of the app. One that this version does not send has none either.
        .filter(|_| {
            let made_here = self.office_made_here(&opening.file_id, opening.session);
            opening.edit.is_some_and(|facts| {
                facts.can_write && (facts.version > 0 || made_here || facts.only_here || facts.not_made_yet)
            })
        });
        // The file a New document just made opens on the bytes it was made from, never on its copy on this PC.
        let made = self
            .office
            .work
            .made_on
            .take()
            .filter(|made| made.file_id == opening.file_id && made.session == opening.session);
        let cancel = opening.cancel.clone();
        let (answers, inbox) = mpsc::channel();
        if let Some(made) = made {
            let _ = answers.send(Ok((opening.session, made.bytes, None)));
            self.engine.wake();
        } else {
            let (engine, file_id, epoch) = (self.engine.clone(), opening.file_id.clone(), opening.epoch);
            let worker_cancel = cancel.clone();
            let edits = edit.is_some();
            let started = std::thread::Builder::new()
                .name("viewer-office-open".into())
                .spawn(move || {
                    let cancel = worker_cancel;
                    let pressed = std::time::Instant::now();
                    let answer: Read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        // This opening carries on a save of the file that waits for its upload, when that is what
                        // it reads.
                        read_for(
                            &*engine,
                            &file_id,
                            recorded,
                            Some(epoch),
                            check::MAX_INPUT_BYTES,
                            &|_: u64, _: u64| {},
                            &cancel,
                        )
                        .map(|read| {
                            // Dm-176: bytes in hand, from the press: a number and a yes/no, nothing of the file.
                            let ms = u64::try_from(pressed.elapsed().as_millis()).unwrap_or(u64::MAX);
                            let here = matches!(
                                read.origin,
                                crate::frames::viewers::source::Origin::ThisPc { .. }
                                    | crate::frames::viewers::source::Origin::ThisPcSyncOff
                            );
                            crate::office_log::open_bytes(here, ms, read.bytes.len() as u64 / 1024);
                            super::note_open_read(here, pressed, ms);
                            // Before the editor starts and its draft is looked at. Refused: the draft asks once more
                            // than it had to.
                            if edits {
                                let _ = engine.recovery_follow(read.session, &file_id);
                            }
                            (read.session, read.bytes, read.staged)
                        })
                    }))
                    .unwrap_or(Err(OpenFileError::Failed));
                    // Nobody waits any more: the bytes are dropped here (wiped), never queued.
                    let answer = if cancel.load(Ordering::SeqCst) {
                        drop(answer);
                        Err(OpenFileError::Cancelled)
                    } else {
                        answer
                    };
                    let _ = answers.send(answer);
                    engine.wake();
                })
                .is_ok();
            if !started {
                log("viewer: could not start a thread for an open file");
                return Body::Failed;
            }
        }
        self.office.shown = Some(Shown {
            file_id: opening.file_id.clone(),
            kind,
            kept,
            session: opening.session,
            account: opening.account.clone(),
            helper,
            cancel,
            edit,
            epoch: opening.epoch,
            staged: None,
            // A document made here is edited from the version its upload becomes: a new file's first.
            base: opening
                .edit
                .map_or(0, |facts| facts.version.max(i64::from(edit.is_some()))),
            restored_base: None,
            inbox: Some(inbox),
            view: None,
            ended: false,
            kept_at: None,
            #[cfg(target_os = "macos")]
            mac_opened: false,
        });
        state(ViewState::Opening)
    }

    /// On a Mac: whether the sandbox starts the helper. Asked once for this source; a refusal is logged once, with the
    /// sandbox's fixed text.
    #[cfg(target_os = "macos")]
    pub(in crate::engine_host::viewer) fn mac_helper_starts(&mut self, helper: &Path) -> bool {
        if let Some(said) = self.office.mac_sandbox_said {
            return said;
        }
        let said = (self.office.mac_sandbox)(helper);
        if let Err(reason) = &said {
            crate::office_log::helper_not_started("the sandbox refused; Quick Look shows Office files", reason);
            #[cfg(test)]
            {
                self.office.mac_refusals_logged += 1;
            }
        }
        self.office.mac_sandbox_said = Some(said.is_ok());
        said.is_ok()
    }

    /// The poll's Office arm. `None`: no Office file of this id is open here (the rest of the poll runs).
    pub(in crate::engine_host::viewer) fn office_poll(&mut self, file_id: &str) -> Option<Option<Body>> {
        self.office.shown.as_ref().filter(|shown| shown.file_id == file_id)?;
        // A lock of the screen covers the document and does not close it (item 7b): nothing moves while it holds, and
        // the same lock opening takes the document up again for the session now.
        if self.office_across_screen_lock(file_id) == super::super::lock::Across::Covered {
            return Some(None);
        }
        let shown = self.office.shown.as_mut().filter(|shown| shown.file_id == file_id)?;
        if shown.ended {
            return Some(None);
        }
        let engine = &self.engine;
        let same_account = engine.account() == shown.account;
        if !(engine.has_session() && engine.session_turn() == shown.session && same_account) {
            // A lock of the screen is sealing the unsaved work (bounded): the editor it comes from ends after that.
            if same_account && engine.has_session() && crate::engine_host::office_host::screen_flush_running() {
                return Some(None);
            }
            // A lock, a sign-out, another account: everything of it goes NOW, on the window's side.
            shown.end(if same_account && engine.has_session() {
                CloseWhy::Locked
            } else {
                CloseWhy::SignedOut
            });
            if let Some(opening) = self.open.as_mut().filter(|opening| opening.file_id == file_id) {
                opening.end();
            }
            // A save that waited for the editor's bytes can never get them: it ends as not done.
            self.office_fail_save();
            return Some(Some(Body::Stopped(Stopped::SessionChanged)));
        }
        if let Some(inbox) = &shown.inbox {
            match inbox.try_recv() {
                Ok(Ok((session, bytes, staged))) if session == shown.session => {
                    shown.inbox = None;
                    shown.staged = staged;
                    let waker = self.engine.clone();
                    // The editor's own wakes (an `Edited`, a tile of the open document) are asked for at once.
                    let editing = shown.edit.is_some();
                    let wake: Wake = Arc::new(move || {
                        if editing {
                            crate::shell::redraw::urgent();
                        }
                        waker.wake();
                    });
                    let wake_again = wake.clone();
                    let recovery = (shown.edit.is_some()).then(|| {
                        recovery::Recovery::new(Arc::new(recovery::EngineBlobs(self.engine.clone())), shown.session)
                    });
                    // An old draft (no content id) equal to the opened bytes is the opened document: dropped.
                    if let Some(recovery) = &recovery {
                        recovery.drop_if_same(&shown.file_id, &bytes);
                    }
                    let mut view = match shown.edit {
                        Some(edit) => {
                            let scratch = engine.office_scratch(shown.session);
                            (self.office.edit_opener)(&shown.helper, edit, bytes, wake, scratch)
                        }
                        None => (self.office.opener)(&shown.helper, shown.kind, bytes, wake),
                    };
                    if shown.edit.is_some() {
                        view.set_wake(wake_again);
                        self.engine.office_install_session_end_hook();
                        if let Some(recovery) = recovery {
                            view.set_recovery(recovery, &shown.file_id, shown.base);
                        }
                    }
                    view.set_kept(shown.kept);
                    shown.view = Some(view);
                    // The file was saved here and the upload has not gone through: the landing is told to the window as
                    // a save's is, and the editor's line says what the save said (`Ui::office_begin_edit`).
                    if let Some(staged) = staged.filter(|staged| staged.continued && shown.edit.is_some()) {
                        self.office
                            .work
                            .note_unsent_save(&**engine, &shown.file_id, shown.session, shown.epoch, &staged);
                        // What is typed now is typed on that save, whoever made it.
                        let after = engine.unlanded_save(shown.session, &shown.file_id, shown.epoch);
                        if let Some(view) = shown.view.as_mut() {
                            view.went_on_from(shown.base, after);
                        }
                    }
                }
                // Read for another session than the one this file was opened for: never shown (dropped, wiped).
                Ok(Ok(_)) => {
                    shown.end(CloseWhy::SignedOut);
                    return Some(Some(Body::Stopped(Stopped::SessionChanged)));
                }
                Ok(Err(error)) => {
                    shown.inbox = None;
                    return Some(match error {
                        OpenFileError::TooLarge { .. } | OpenFileError::OverLimit => Some(Body::OfficeState(
                            StateBody::new(ViewState::NoPreview(Reason::TooLarge), shown.kept),
                        )),
                        error => body_of(error),
                    });
                }
                Err(mpsc::TryRecvError::Empty) => return Some(None),
                Err(mpsc::TryRecvError::Disconnected) => {
                    shown.inbox = None;
                    return Some(Some(Body::Failed));
                }
            }
        }
        let body = shown.view.as_mut().and_then(OfficeView::poll);
        #[cfg(target_os = "macos")]
        {
            let was_opening = !shown.mac_opened;
            shown.mac_opened |= matches!(&body, Some(body) if !matches!(body, Body::OfficeState(_)));
            if was_opening
                && mac_start_failed(body.as_ref())
                && let Some(body) = self.mac_start_failed(file_id)
            {
                return Some(Some(body));
            }
        }
        // The editor's save, once its bytes are here.
        self.office_pump_save(file_id);
        Some(body)
    }

    /// Dm-84, on a Mac: the helper of the Office file open now could not start (the sandbox refused it twice, or it
    /// stopped before the document opened). Quick Look shows the document instead, as it does when there is no
    /// helper (dm-74, 80(c)), with one line in the log; never the page that says the viewer stopped. The helper and
    /// what it held go first. A type Quick Look does not show gets the page with the other apps. Try again on that
    /// page opens the file anew, so the editor is tried again.
    #[cfg(target_os = "macos")]
    pub(in crate::engine_host::viewer) fn mac_start_failed(&mut self, file_id: &str) -> Option<Body> {
        let name = self
            .open
            .as_ref()
            .filter(|opening| opening.file_id == file_id)
            .map(|opening| opening.name.clone())?;
        let shown = self.office.shown.as_mut().filter(|shown| shown.file_id == file_id)?;
        let (session, account, edit) = (shown.session, shown.account.clone(), shown.edit.is_some());
        let kept = shown.kept;
        // The helper ends and what it held goes, as `Shown::end`, but the opening's cancel stays: it is Quick Look's
        // opening from here, and a set cancel would end its work.
        shown.inbox = None;
        if let Some(mut view) = shown.view.take() {
            view.close(CloseWhy::Closed);
        }
        shown.ended = true;
        crate::office_log::helper_not_started(
            "the helper could not start; macOS shows the file",
            if edit { "edit" } else { "view" },
        );
        Some(
            self.mac_begin(session, account, file_id, &name)
                .unwrap_or_else(|| helper_missing(kept)),
        )
    }

    /// The Office file of `file_id`, while its session is the session.
    pub(super) fn office_view(&self, file_id: &str) -> Option<&OfficeView> {
        let shown = self.office.shown.as_ref()?;
        let current = self.engine.has_session()
            && self.engine.session_turn() == shown.session
            && self.engine.account() == shown.account;
        (shown.file_id == file_id && !shown.ended && current)
            .then_some(shown.view.as_ref())
            .flatten()
    }

    /// How much longer the open editor's answers are kept from the window for the pixels of a key
    /// ([`OfficeView::held_for`]): the window is woken then, so no answer waits longer than the hold.
    pub(in crate::engine_host::viewer) fn office_hold_left(&self) -> Option<std::time::Duration> {
        self.office
            .shown
            .as_ref()
            .and_then(|shown| shown.view.as_ref())
            .and_then(OfficeView::held_for)
    }

    /// As [`Self::office_view`], to change it.
    pub(in crate::engine_host::viewer) fn office_view_mut(&mut self, file_id: &str) -> Option<&mut OfficeView> {
        let current = self.engine.has_session()
            && self.office.shown.as_ref().is_some_and(|shown| {
                self.engine.session_turn() == shown.session && self.engine.account() == shown.account
            });
        let shown = self.office.shown.as_mut()?;
        (shown.file_id == file_id && !shown.ended && current)
            .then_some(shown.view.as_mut())
            .flatten()
    }

    pub(in crate::engine_host::viewer) fn office_picture_of(
        &self,
        file_id: &str,
        which: OfficePicture,
    ) -> Option<rune::Pixels> {
        self.office_view(file_id)?.picture(which)
    }

    pub(in crate::engine_host::viewer) fn office_cells_of(
        &self,
        file_id: &str,
        sheet: u32,
        row: u32,
        col: u32,
        rows: u32,
        cols: u32,
    ) {
        if let Some(view) = self.office_view(file_id) {
            view.wants_cells(sheet, row, col, rows, cols);
        }
    }

    /// Try again on an Office file whose renderer stopped: the same renderer starts once more (the host's rule), with
    /// the bytes it holds. `None`: not that case (the source opens the file again).
    pub(in crate::engine_host::viewer) fn office_retry(
        &mut self,
        file_id: &str,
    ) -> Option<Result<OpenFile, OpenError>> {
        let shown = self
            .office
            .shown
            .as_mut()
            .filter(|shown| shown.file_id == file_id && !shown.ended)?;
        let kept = shown.kept;
        if !shown.view.as_mut()?.retry() {
            return None;
        }
        let edit = self.open.as_ref().and_then(|opening| opening.edit);
        Some(self.facts_now(file_id).map(|(_, _, facts)| {
            let mut state = StateBody::new(ViewState::Opening, kept);
            state.tries = 1;
            file_of(file_id, facts, Body::OfficeState(state), edit)
        }))
    }

    /// The bytes of a document just made are for that file's own open, no other.
    pub(in crate::engine_host::viewer) fn office_forget_made_but(&mut self, file_id: &str) {
        if self
            .office
            .work
            .made_on
            .as_ref()
            .is_some_and(|made| made.file_id != file_id)
        {
            self.office.work.made_on = None;
        }
    }

    /// The Office file is left: its renderer ends, its pictures and text go. A save that waits for its landing is not
    /// asked about any more: the next opening has a number of its own.
    pub(in crate::engine_host::viewer) fn office_left(&mut self) {
        self.office.work.forget_unconfirmed();
        if let Some(mut shown) = self.office.shown.take() {
            shown.end(CloseWhy::Closed);
        }
    }
}

/// Dm-84, on a Mac: the body a poll gave says the helper could not start, or stopped before the document opened (the
/// caller knows it had not opened): Quick Look shows the file then. A helper that said the file itself cannot be shown
/// (password, damaged, too large, another type) is not this.
#[cfg(target_os = "macos")]
fn mac_start_failed(body: Option<&Body>) -> bool {
    matches!(
        body,
        Some(Body::OfficeState(StateBody {
            state: ViewState::Stopped { .. } | ViewState::NoPreview(Reason::NotOnThisComputer),
            ..
        }))
    )
}

/// The body when the helper is not there. Windows ships it, so its absence is a failure (Stopped). On a Mac the helper
/// may be absent or refused by the sandbox (nothing is parsed unconfined): Quick Look shows the document then
/// (`office_begin`'s macOS arm, dm-70, dm-80), and only a document Quick Look does not show reaches this: a plain
/// "no preview here" with the other apps (task 63's page), never a failure.
pub(super) fn helper_missing(kept: bool) -> Body {
    if cfg!(target_os = "macos") {
        // Task 63's page: Open with the default app / another app / Show in Finder.
        Body::NotPreviewable(crate::frames::viewers::source::NoPreview::OfficeUnavailable)
    } else {
        Body::OfficeState(StateBody::new(ViewState::Stopped { retried: true }, kept))
    }
}

#[cfg(test)]
mod helper_missing_tests {
    use super::*;

    #[test]
    fn missing_helper_is_no_preview_on_macos_and_stopped_elsewhere() {
        if cfg!(target_os = "macos") {
            assert!(matches!(helper_missing(true), Body::NotPreviewable(_)));
        } else {
            assert!(matches!(helper_missing(true), Body::OfficeState(_)));
        }
    }
}
