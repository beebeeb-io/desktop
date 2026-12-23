//! What did not load because Beebeeb could not be reached is asked again once it was (an app that starts at login
//! before the network is up, a laptop that wakes): the one place that does.
//!
//! The signal is the engine's own: Beebeeb answered one of its calls (`TrayInputs::server_answers` moved,
//! `Shell::refresh`): the pull of a check, before its queue is sent, or while sync is paused the engine's own small
//! calls. On it every source is asked for what it is missing: only what FAILED for want of a connection,
//! once (`AccountCallError::asks_again`: no connection, or a gateway saying Beebeeb is away), and never what Beebeeb
//! refused (a session that ended, no plan) nor anything while the session gate is closed.
//! No timer of its own: with nothing missing an answer costs a few comparisons. After a round that asked something, the
//! next one waits [`RETRY_AFTER`] at least, for the first answer after it.
//!
//! What asks again by itself is not here: the Trash's count (`engine_host::trash::count`), the flyout's storage, the
//! updater (its own back-off), the thumbnails, and Photos (it reads this device's own state).

use std::time::Instant;

use rune::Tx;

use crate::State;
use crate::engine_host::trash::RETRY_AFTER;

/// At the end of a poll's reads. The answers come in with the later polls, like every read's.
pub(super) fn after_beebeeb_was_reached(s: &mut State, tx: &mut Tx) {
    if !s.shell.reached
        || s.shell.asked_again.is_some_and(|at| at.elapsed() < RETRY_AFTER)
        || !super::session_gate::open(s)
    {
        return;
    }
    s.shell.reached = false;
    let mut asked = super::storage_view::ask_again(s);
    asked |= s.global.source.ask_again();
    asked |= s.settings.source.ask_again();
    asked |= s.settings.drive.ask_again();
    asked |= s.account.source.as_mut().is_some_and(|source| source.ask_again());
    asked |= s.actions.source.ask_pins_again();
    asked |= s.backups.source.as_mut().is_some_and(|source| source.ask_again());
    // These two wait for what is open over their rows, as after every check.
    if s.frames.shared.source.unreached() {
        crate::frames::shared::after_a_check(s);
        asked = true;
    }
    if s.frames.trash.source.unreached() {
        crate::frames::trash::after_a_check(s);
        asked = true;
    }
    if asked {
        s.shell.asked_again = Some(Instant::now());
        // The sources' own polls ran before this: one more look, which then keeps looking while a read is out.
        tx.wake_after(crate::frames::settings::POLL_EVERY);
    }
}
