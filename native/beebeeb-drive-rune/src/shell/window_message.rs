//! Files draws its own messages; the other sections and Settings have no line for the few that can come while they
//! show. This draws those, at a toast's own place: "Link copied", and a place or item that did not open. No button:
//! Try again stays Files' own.

use rune::{Cx, El, el};

use super::app::Section;
use super::registry::FrameGroup;
use crate::State;
use crate::frames::files::Toast;
use crate::frames::files::source::Action;
use crate::theme::tokens;
use crate::ui::toast::{self, Lead};

/// The message this window draws over a section that is not Files, or over Settings.
fn message(s: &State) -> Option<(Toast, Lead)> {
    let group = super::registry::group_for(&s.shell.app);
    let place = match group {
        FrameGroup::Section(section) if section != Section::Files => Some(section),
        FrameGroup::Settings(_) if s.settings.toast.is_none() && s.settings.said.is_none() => None,
        _ => return None,
    };
    match s.live_toast()? {
        // Photos says it itself (`photos::session::link_toast`).
        Toast::LinkCopied if place != Some(Section::Photos) => Some((Toast::LinkCopied, Lead::Check)),
        failed @ Toast::Failed(Action::OpenInFileExplorer | Action::ShowInFileExplorer | Action::Open, _) => {
            Some((failed, Lead::Warn))
        }
        _ => None,
    }
}

/// Over the window while a message of [`message`] lives. One parent whether it shows or not, so the frame behind keeps
/// its identity when the message comes and goes.
pub fn over(s: &State, cx: &mut Cx<State>, behind: El) -> El {
    let window = el().key("window-with-message").w_full().h_full().child(behind);
    let Some((shown, lead)) = message(s) else {
        return window;
    };
    let t = tokens::theme(crate::theme::dark(cx));
    let said = match shown {
        Toast::Failed(action, why) => {
            // A failure is read at once.
            toast::toast_with("window-message", &Toast::failure(action, why), lead, None, &t).role("alert")
        }
        _ => toast::toast_with("window-message", "Link copied", lead, None, &t),
    };
    window.child(toast::layer(said))
}
