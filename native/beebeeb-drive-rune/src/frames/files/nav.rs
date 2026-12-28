//! Back, Forward and the enclosing folder of the Files window, as the toolbar's arrows and the keys take them: one place
//! for the steps and for when they can be taken, so the Mac's View menu (⌘[, ⌘] and ⌘↑, `shell::history`) asks what the
//! arrows ask and never a second history (fix-all 2, item 10: the menu's Back walked the shell's route history, which
//! has nothing in a folder, so ⌘[ left a person in the folder they were in while the arrow went out of it).
//!
//! The window's history is its own: the folders it opened (`State::files.back`) and the ones Back left
//! (`State::actions.forward`). The steps are `State::back`, `State::forward` and `State::open_crumb`; this file adds
//! what the keys add (the keyboard stays in the list) and the one question the menu asks before a step.
//!
//! Must not: read the engine, or name a folder in a log.

use rune::Tx;

use super::keys::focus_list;
use crate::State;

/// Nothing of the window has the keyboard or the place: no dialog, no name being typed in a row, no open menu, no
/// message, and Search is not over the folder (its toolbar draws Back and Forward off). The menu takes no step while
/// something else is in front; the arrows are behind the dialog's scrim then, and a key is the dialog's.
pub fn steady(s: &State) -> bool {
    !crate::shell::host::files_modal(s) && !crate::frames::search::holds_back(s)
}

/// The toolbar's Back is live: the window opened a folder since it was on the top (or since it came back to it).
pub fn can_back(s: &State) -> bool {
    steady(s) && s.can_go_back()
}

/// The toolbar's Forward is live: Back left a folder and nothing was opened since.
pub fn can_forward(s: &State) -> bool {
    steady(s) && s.can_go_forward()
}

/// There is a folder above this one: the title shows a path of two or more.
pub fn can_up(s: &State) -> bool {
    steady(s) && s.listing.path.len() >= 2
}

/// How many folders Back would walk over (the window's own history), for the log line of a key.
pub fn back_depth(s: &State) -> usize {
    s.files.back.len()
}

/// How many folders Forward would walk over.
pub fn forward_depth(s: &State) -> usize {
    s.actions.forward.len()
}

/// How many folders are above this one.
pub fn up_depth(s: &State) -> usize {
    s.listing.path.len().saturating_sub(1)
}

/// Back, as the arrow and Alt+Left take it, and the keyboard stays in the list. `true`: the folder shown changed.
pub fn back(s: &mut State, tx: &mut Tx) -> bool {
    let moved = s.back();
    if moved {
        s.place_list(tx);
        focus_list(s, tx);
    }
    moved
}

/// Forward, as the arrow and Alt+Right take it. `true`: the folder shown changed.
pub fn forward(s: &mut State, tx: &mut Tx) -> bool {
    let moved = s.forward();
    if moved {
        s.place_list(tx);
        focus_list(s, tx);
    }
    moved
}

/// The folder above this one (a click on the crumb before the last, and Alt+Up). `true`: there is one and it was asked
/// for (the window may still refuse it with no session).
pub fn up(s: &mut State, tx: &mut Tx) -> bool {
    let Some(index) = s.listing.path.len().checked_sub(2) else {
        return false;
    };
    // Above a folder somebody else shares stands the section Shared: the Files list is no longer shown.
    if s.listing.path[index].is_shared() {
        s.open_crumb(index);
        return true;
    }
    s.open_crumb(index);
    s.place_list(tx);
    focus_list(s, tx);
    true
}
