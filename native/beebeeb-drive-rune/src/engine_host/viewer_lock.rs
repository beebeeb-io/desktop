//! An open file across a lock of the screen (fix-all 2, item 7b). Run 1 and 2 of the real-app lane: the app locked itself
//! (the default lock, five minutes), closed the open document, and read it from the server again after the unlock, with
//! its typed text, scroll and zoom gone. A lock covers the window; it does not close what is open in it.
//!
//! What core says (`flows::lock`, the two-level lock): the SCREEN lock keeps the key loaded and the work running, and the
//! host shows nothing of the account. So while the screen is locked this source keeps what the window holds of the file
//! exactly as it is, hands the window nothing and takes nothing from it, and the window draws the lock screen (nothing of
//! the file). The lock moves the session's turn (`Engine::session_turn`: every answer asked for before it is for another
//! turn); when the SAME lock opens (the turn is the one the lock made, no sign-out, no closed vault, no other account in
//! between) the opening is stamped for the session now and goes on: the same decrypted content, no second read.
//!
//! What this is not: a closed vault (the key left memory: the old rule ends the file, [`EngineViewerSource::poll`]), a
//! sign-out or another account (the same), and a file that was still being read when the lock came (its answer is for
//! another turn: it ends, and the route opens it again after the unlock). The Office editor's part is in
//! `viewer_office/glue.rs`, the helper's in `office_host.rs`.
//!
//! Must not: hand out content or take a press while the screen is locked; keep a file across a lock of another kind;
//! log a name, an id or a byte.

use super::*;

/// What a poll finds of an open file at a lock of the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Across {
    /// Not this: the session rule decides, as for a sign-out.
    Not,
    /// The screen is locked and the file is held, covered: nothing moves.
    Covered,
    /// The screen opened again on the lock that covered it: the file was taken up again for the session now.
    Back,
}

impl<E: ViewerEngine> EngineViewerSource<E> {
    /// The lock a file is held across still holds it: the screen is locked now, or it just opened on the very lock the
    /// file was held across (`kept_at` is that lock's turn) and the poll has not taken the file up again yet. The window
    /// reads the gate a poll later than the engine opens it, so for that one poll the route is still on the lock screen
    /// and the file must not be closed because of it.
    pub(super) fn lock_holds(&self, kept_at: Option<SessionGeneration>) -> bool {
        self.engine.screen_locked()
            || kept_at.is_some_and(|turn| self.engine.screen_open() && self.engine.session_turn() == turn)
    }

    /// Whether `file_id` is held across a lock of the screen (the window's `sync` asks, before it closes a file the
    /// route left): the file's content is held (not still being read), it is the same account, no media plays for it,
    /// and the lock holds ([`Self::lock_holds`]). Read from the engine as it is NOW: the window asks before its first
    /// poll after the lock, and again before its first poll after the unlock.
    pub(super) fn kept_across_screen_lock(&self, file_id: &str) -> bool {
        if !self.engine.has_session() {
            return false;
        }
        if let Some(office) = self.office_kept_across_screen_lock(file_id) {
            return office;
        }
        if self.media.shows(file_id) {
            return false;
        }
        self.open.as_ref().is_some_and(|opening| {
            opening.file_id == file_id
                && !opening.ended
                && opening.holds
                && !opening.fetching
                && self.lock_holds(opening.kept_at)
                && self.engine.account() == opening.account
        })
    }

    /// The poll's look at a file whose session moved on: covered while the screen is locked, taken up again when the
    /// same lock opens. [`Across::Not`] leaves everything to the session rule.
    pub(super) fn across_screen_lock(&mut self, file_id: &str) -> Across {
        let engine = self.engine.clone();
        let locked = engine.screen_locked();
        let Some(opening) = self
            .open
            .as_mut()
            .filter(|opening| opening.file_id == file_id && !opening.ended)
        else {
            return Across::Not;
        };
        // The common case, every frame: no lock, none held.
        if !locked && opening.kept_at.is_none() {
            return Across::Not;
        }
        let same_account = engine.has_session() && engine.account() == opening.account;
        if !(same_account && opening.holds && !opening.fetching) {
            opening.kept_at = None;
            return Across::Not;
        }
        if locked {
            if opening.kept_at.is_none() {
                crate::engine_host::lock_log::kept_open_file();
            }
            opening.kept_at = Some(engine.session_turn());
            return Across::Covered;
        }
        let Some(turn) = opening.kept_at.take() else {
            return Across::Not;
        };
        // The lock opened: the SAME lock, or it went another way (a closed vault, a sign-in again) and the session rule
        // ends the file below.
        if !(engine.screen_open() && engine.session_turn() == turn) {
            return Across::Not;
        }
        let session = engine.session_turn();
        // A new opening of the engine's; the saves of the opening before the lock are carried over below. The facts are read again for
        // the session (the version the view holds stays what it was: a newer one raises the banner as usual).
        let epoch = engine.begin_opening(session, file_id);
        opening.session = session;
        // The window keeps the same document: the refused saves of the opening before the lock are still its own.
        engine.carry_saves(file_id, opening.epoch, epoch);
        opening.epoch = epoch;
        if let Some(edit) = engine.edit_facts(session, file_id, epoch) {
            opening.edit = Some(edit);
        }
        // An answer a worker began under the turn before the lock is not this opening's.
        self.changes.openings += 1;
        opening.serial = self.changes.openings;
        crate::engine_host::lock_log::back_as_it_was();
        Across::Back
    }
}
