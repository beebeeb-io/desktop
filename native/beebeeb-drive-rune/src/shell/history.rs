//! What Back, Forward and Enclosing Folder do for the window in front, and whether they can: the Mac's View menu (⌘[, ⌘] and
//! ⌘↑, `macos_menu`) asks here, and takes the step the toolbar's arrow of that window takes (fix-all 2, item 10: the
//! menu's Back walked the shell's route history, which has nothing in a folder, so ⌘[ left a person in the folder they
//! were in while the toolbar's arrow went out of it).
//!
//! Which history a window has is its own, as the toolbars draw it:
//!
//! | In front | Back | Forward | Enclosing Folder |
//! | --- | --- | --- | --- |
//! | Files, Backups | the folder opened before (`frames::files::nav`) | the folder Back left | the folder above |
//! | Photos | closes the open photo | none | none |
//! | an open file | closes it | none | none |
//! | Shared, Trash, this Mac's two lists | the shell's route history | the same, forward | none |
//! | Settings | closes Settings | none | none |
//!
//! Nothing steps while the gate is shut, the wake cover is up, a dialog is in front, or the Files window has a name being
//! typed, a menu, a message or Search over its folder (its toolbar draws Back and Forward off): the same states in which
//! the arrows are behind a scrim or off.
//!
//! Must not: read the engine, or name a folder.

use rune::Tx;

use super::app::{Event, GateState, Outcome, Section};
use super::host::dispatch;
use super::registry::{self, FrameGroup};
use crate::State;

/// Which of the three steps can be taken now, as the menu shows them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Nav {
    pub back: bool,
    pub forward: bool,
    pub up: bool,
}

impl Nav {
    /// Nothing can be taken (the menu's start, and every closed window).
    pub const OFF: Nav = Nav {
        back: false,
        forward: false,
        up: false,
    };
}

/// The three steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Back,
    Forward,
    Up,
}

/// The Files window and Backups, the Files window on the Backups folder.
fn files_window(group: FrameGroup) -> bool {
    matches!(group, FrameGroup::Section(Section::Files | Section::Backups))
}

/// What the window in front can step now: the state of its toolbar's arrows, and Enclosing Folder where it has one.
pub fn nav(s: &State) -> Nav {
    use crate::frames::files::nav as files;
    let app = &s.shell.app;
    if app.gate() != GateState::Ready || app.dialog().is_some() || registry::covered(s) {
        return Nav::OFF;
    }
    match registry::group_for(app) {
        FrameGroup::Section(Section::Files | Section::Backups) => Nav {
            back: files::can_back(s),
            forward: files::can_forward(s),
            up: files::can_up(s),
        },
        // Photos: Back leaves an open photo; in the grid there is nowhere to go back to (its toolbar says so).
        FrameGroup::Section(Section::Photos) => Nav {
            back: s.photos.viewing().is_some(),
            ..Nav::OFF
        },
        // An open file: the toolbar's Back closes it, and it has no Forward.
        FrameGroup::Viewer => Nav { back: true, ..Nav::OFF },
        // The other sections' toolbars walk the shell's route history (`frames::history`).
        FrameGroup::Section(_) => {
            let (back, forward) = crate::frames::history(s);
            Nav {
                back,
                forward,
                up: false,
            }
        }
        // Settings has no toolbar: Back leaves it, as Alt+Left and Esc do.
        FrameGroup::Settings(_) => Nav {
            back: app.can_go_back(),
            forward: app.can_go_forward(),
            up: false,
        },
        _ => Nav::OFF,
    }
}

/// How many folders the step walks over, for the line a key leaves in the log: the Files window's own history, 0 where
/// the window has none.
pub fn depth(s: &State, step: Step) -> usize {
    use crate::frames::files::nav as files;
    if !files_window(registry::group_for(&s.shell.app)) {
        return 0;
    }
    match step {
        Step::Back => files::back_depth(s),
        Step::Forward => files::forward_depth(s),
        Step::Up => files::up_depth(s),
    }
}

/// One step, as the toolbar's arrow of the window in front takes it. `false`: it cannot be taken now (the menu item is
/// off then too), or the window refused it. Never opens a window: it acts on the one that is open.
pub fn go(s: &mut State, tx: &mut Tx, step: Step) -> bool {
    use crate::frames::files::nav as files;
    let can = nav(s);
    let allowed = match step {
        Step::Back => can.back,
        Step::Forward => can.forward,
        Step::Up => can.up,
    };
    if !allowed {
        return false;
    }
    let group = registry::group_for(&s.shell.app);
    if files_window(group) {
        return match step {
            Step::Back => files::back(s, tx),
            Step::Forward => files::forward(s, tx),
            Step::Up => files::up(s, tx),
        };
    }
    match (group, step) {
        (FrameGroup::Section(Section::Photos), Step::Back) => {
            s.photos.close_viewer();
            s.photos.come_back(tx);
            true
        }
        (FrameGroup::Viewer, Step::Back) => {
            crate::frames::viewers::close(s);
            true
        }
        (_, Step::Back) => dispatch(s, Event::Back) == Outcome::Changed,
        (_, Step::Forward) => dispatch(s, Event::Forward) == Outcome::Changed,
        (_, Step::Up) => false,
    }
}

/// One line for a step a key took (the Mac's View menu item, which its key equivalent runs): which step, how deep the
/// window's history was, and whether the window moved. Words and numbers only, never a folder: on stderr, and in the log
/// file, so a Mac launched from the Dock can be read too.
pub fn log_key_step(step: Step, depth: usize, moved: bool) {
    let word = match step {
        Step::Back => "back",
        Step::Forward => "forward",
        Step::Up => "up",
    };
    eprintln!("beebeeb files: {word} (key) depth={depth} moved={moved}");
    match step {
        Step::Back => tracing::info!(depth, moved, "files: back (key)"),
        Step::Forward => tracing::info!(depth, moved, "files: forward (key)"),
        Step::Up => tracing::info!(depth, moved, "files: up (key)"),
    }
}
