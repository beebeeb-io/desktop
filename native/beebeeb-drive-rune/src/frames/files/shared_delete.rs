//! The question before a delete in a folder somebody else shared, where Undo could not bring the item back: it goes for
//! everybody. Asked once in a session; the engine decides when (`ActionError::AskFirst`) and has sent nothing.
//!
//! The answer comes after the press, so the question waits ([`super::to_trash::Ui::ask`]) while another dialog, a menu
//! or a name being typed is open, or an open file or Settings is shown. It opens in the section the person is in then: the
//! press can have been in the viewer over any of them. Photos asks with the same dialog (`photos::session`).

use super::Toast;
use super::dialogs::{self, Dialog};
use super::source::{Action, ActionError};
use super::to_trash::Moving;
use crate::State;
use crate::frames::photos::source::PhotoId;
use crate::shell::app::Section;
use crate::shell::registry::{self, FrameGroup};
use crate::theme::tokens::{self, Theme};
use crate::ui::{banner, dialog, settings_dialog};
use rune::{Cx, El, Tx, el};

/// What the question is about.
#[derive(Clone, Debug)]
pub enum Asked {
    /// Rows of Files, with the places they had at the press.
    Files(Vec<Moving>),
    /// Photos.
    Photos(Vec<PhotoId>),
}

impl State {
    /// Is nothing open that the question would take away?
    pub(crate) fn free_for_a_question(&self) -> bool {
        self.actions.dialog.is_none() && self.actions.menu.is_none() && self.actions.rename.is_none()
    }

    /// Is a section shown, with nothing of its own open that the question would cover?
    fn section_takes_a_question(&self) -> bool {
        let shared = &self.frames.shared;
        match registry::group_for(&self.shell.app) {
            FrameGroup::Section(Section::Files | Section::Backups) => true,
            FrameGroup::Section(Section::Photos) => self.photos.dialog.is_none() && self.photos.menu.is_none(),
            FrameGroup::Section(Section::Shared) => shared.dialog.is_none() && shared.menu.is_none(),
            FrameGroup::Section(Section::Trash) => shared.dialog.is_none() && self.frames.trash.menu.is_none(),
            FrameGroup::Section(Section::SyncHistory | Section::AvailableOffline) => {
                self.this_pc.menu.is_none() && !self.this_pc.confirm_remove_all && self.this_pc.asking.is_none()
            }
            _ => false,
        }
    }

    /// Opens the question for the rows that wait for it. `true`: it is open now.
    pub(super) fn ask_shared_delete(&mut self) -> bool {
        if self.actions.trash.ask.is_empty() || !self.free_for_a_question() || !self.section_takes_a_question() {
            return false;
        }
        let rows = std::mem::take(&mut self.actions.trash.ask);
        self.actions.dialog = Some(Dialog::SharedDelete(Asked::Files(rows)));
        true
    }

    /// Delete, in the question: the same items are asked for again, and the engine lets them go.
    pub fn agree_shared_delete(&mut self, tx: &mut Tx) {
        if !matches!(self.actions.dialog, Some(Dialog::SharedDelete(_))) || self.refused_in_a_dialog() {
            return;
        }
        let Some(Dialog::SharedDelete(asked)) = self.actions.dialog.take() else {
            return;
        };
        self.focus_list(tx);
        self.actions.source.agree_to_shared_deletes();
        let rows = match asked {
            Asked::Photos(ids) => return self.photos.trash_agreed(&ids),
            Asked::Files(rows) => rows,
        };
        let items: Vec<_> = rows.iter().map(|row| row.item.clone()).collect();
        match self.actions.source.trash(&items) {
            // Accepted: said, with what Undo can do, once it is answered (`State::trash_answered`).
            Ok(()) => self.actions.trash.moving.extend(rows),
            Err(why) => {
                self.actions.trash.again = Some(match why {
                    ActionError::InFlight => Vec::new(),
                    _ => items.iter().map(|item| item.id.clone()).collect(),
                });
                self.show_toast(Toast::Failed(Action::Trash, why), tx);
            }
        }
    }
}

/// The question over `behind`, in the sections that do not draw the dialogs of Files themselves.
pub(crate) fn over(s: &State, cx: &mut Cx<State>, behind: El) -> El {
    let Some(Dialog::SharedDelete(asked)) = &s.actions.dialog else {
        return behind;
    };
    let undrawn = matches!(
        registry::group_for(&s.shell.app),
        FrameGroup::Section(Section::Shared | Section::Trash | Section::SyncHistory | Section::AvailableOffline)
    );
    if !undrawn {
        return behind;
    }
    let t = tokens::theme(crate::theme::dark(cx));
    el().key("window-with-shared-delete").w_full().h_full().child(behind).child(view(asked, &t))
}

pub(super) fn view(asked: &Asked, t: &Theme) -> El {
    let (count, title) = match asked {
        Asked::Files(rows) => match rows.as_slice() {
            [one] => (1, one.item.name.clone()),
            many => (many.len(), format!("{} items", many.len())),
        },
        Asked::Photos(ids) if ids.len() == 1 => (1, "1 photo".to_string()),
        Asked::Photos(ids) => (ids.len(), format!("{} photos", ids.len())),
    };
    let words = if count == 1 {
        "This also deletes it for everybody. Delete?"
    } else {
        "This also deletes them for everybody. Delete?"
    };
    let card = dialog::dialog(
        dialog::Dialog {
            alert: true,
            head: dialog::Head::Title {
                title: &title,
                sub: Some(dialog::Sub::Wrap(words)),
            },
            foot: dialog::Foot::Row(vec![
                banner::pressable(settings_dialog::button_danger(0, "Delete", t), State::agree_shared_delete),
                banner::pressable(
                    settings_dialog::button(1, "Cancel", settings_dialog::Weight::Quiet, t),
                    State::close_dialog,
                ),
            ]),
            // Enter is Cancel's: never a destructive answer.
            enter: Some(1),
            ..dialog::Dialog::new("dlg", &title, 380.0)
        },
        t,
    )
    .description(words);
    dialogs::layered("Shared delete", dialog::scrim(32.0, card, t))
}
