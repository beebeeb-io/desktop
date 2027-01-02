//! The offer to bring back an unsaved editing: the words and banners the editor shows after the helper stopped, when an
//! opened file has a kept blob, and after unlock.
//!
//! - After a helper restart (`EditUi::restored` is set): "The editor stopped. Your changes up to 14:32 are restored.
//!   The undo history is gone."
//! - A second crash within a minute (`EditUi::stopped` after a restore): read-only, with "Save the restored copy" (the
//!   Keep both path: the copy is saved next to the file).
//! - Opening a file that has a blob (the source's `recovery`): "Unsaved changes to <name> from 14:32." with Restore and
//!   Discard (the source's `restore`, `discard_recovery`; `engine_host::viewer_office::recovery` keeps the blobs).
//! - After unlock, one notice for the account's blobs ([`unlocked_words`]); the shell's call is w05-wire-shell's.
//!
//! Must not: show a blob of another account (the engine never opens one), or put a file's name in a log.

use rune::{El, Tx, row};

use crate::theme::scale::{self as sc, space};
use crate::State;
use crate::frames::files::Toast;
use crate::frames::office::edit::EditUi;
use crate::frames::viewers::source::{Keep, RecoveryOffer};
use crate::frames::viewers::{self};
use crate::theme::tokens::{self, Theme};
use crate::ui::button::{self, ButtonState, Size, Variant};
use crate::ui::kit;

/// After a restart with no edits to bring back.
pub const RESTORED_SAVED: &str = "Restored from the last saved copy";

pub const KEEP_BOTH: &str = "Save the restored copy";
pub const RESTORE: &str = "Restore";
pub const DISCARD: &str = "Discard";

/// What shows over the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Banner {
    /// The helper restarted; the document is the snapshot from `at`.
    Restored { at: String },
    /// The helper restarted with nothing typed since the last save: the saved copy is back, nothing was lost.
    RestoredSaved,
    /// The person's own Restore of kept changes: no editor stopped.
    Brought { at: String },
    /// A second crash: read-only; the last snapshot (from `at`, when there is one) can be saved as a copy.
    ReadOnly { at: Option<String> },
    /// A kept editing of this file from `at`.
    Offer { at: String },
    /// What was typed when the other version was chosen, from `at` (empty: not known): kept until the file is closed.
    SetAside { at: String },
}

/// After a restart.
pub fn restored_words(at: &str) -> String {
    format!("The editor stopped. Your changes up to {at} are restored. The undo history is gone.")
}

/// After the person pressed Restore on kept changes.
pub fn brought_words(at: &str) -> String {
    format!("Your unsaved changes from {at} are restored. The undo history is gone.")
}

/// After a second crash.
pub fn read_only_words() -> &'static str {
    "The editor stopped again. This document is read-only now."
}

/// Opening a file that has a blob.
pub fn offer_words(name: &str, at: &str) -> String {
    format!("Unsaved changes to {name} from {at}.")
}

/// Over the other version, which the person chose.
pub fn set_aside_words(at: &str) -> String {
    if at.is_empty() {
        "Your changes are kept until you close this file.".to_string()
    } else {
        format!("Your changes from {at} are kept until you close this file.")
    }
}

/// After unlock: how many files have a kept editing, and the one's name when it is one (`None`: it is not known).
pub fn unlocked_words(count: usize, name: Option<&str>) -> Option<String> {
    match (count, name) {
        (0, _) => None,
        (1, Some(name)) => Some(format!("Unsaved changes to {name} were kept on {device}.", device = beebeeb_engine::device_word!())),
        (1, None) => Some(concat!("Unsaved changes to a file were kept on ", beebeeb_engine::device_word!(), ".").to_string()),
        (n, _) => Some(format!("Unsaved changes to {n} files were kept on {device}.", device = beebeeb_engine::device_word!())),
    }
}

/// What to show: the editor's own state first (a stopped editor is more urgent than an offer), but a kept editing that
/// waits for its answer goes before "nothing was lost": the document takes no change until it is answered.
pub fn banner(edit: Option<&EditUi>, offer: Option<&RecoveryOffer>) -> Option<Banner> {
    if let Some(edit) = edit {
        if edit.stopped {
            return Some(Banner::ReadOnly {
                at: edit.restored.clone(),
            });
        }
        if let Some(at) = edit.restored.as_ref().filter(|_| !(edit.restored_clean && offer.is_some())) {
            let at = at.clone();
            return Some(if edit.restored_by_you {
                Banner::Brought { at }
            } else if edit.restored_clean {
                Banner::RestoredSaved
            } else {
                Banner::Restored { at }
            });
        }
    }
    offer.map(|offer| Banner::Offer { at: offer.at.clone() })
}

/// [`banner`] of the open document: an offer of what was set aside for the other version says so.
pub fn banner_of(ui: &viewers::Ui) -> Option<Banner> {
    match banner(ui.office.edit.as_ref(), ui.office.recovery.as_ref())? {
        Banner::Offer { at } if ui.set_aside => Some(Banner::SetAside { at }),
        banner => Some(banner),
    }
}

/// The banner's sentence. `name` is the open file's.
pub fn words(banner: &Banner, name: &str) -> String {
    match banner {
        Banner::Restored { at } => restored_words(at),
        Banner::RestoredSaved => RESTORED_SAVED.to_string(),
        Banner::Brought { at } => brought_words(at),
        Banner::ReadOnly { at: Some(at) } => format!("{} Your changes up to {at} can be kept as a copy.", read_only_words()),
        Banner::ReadOnly { at: None } => read_only_words().to_string(),
        Banner::Offer { at } => offer_words(name, at),
        Banner::SetAside { at } => set_aside_words(at),
    }
}

/// A change the editor did not take, or one about to be typed: while a kept editing of the file waits for its answer the
/// document takes none, because its draft would take the kept one's place. `true`: that is why, and the person was told.
pub fn answer_first(ui: &mut viewers::Ui) -> bool {
    let waits = matches!(banner_of(ui), Some(Banner::Offer { .. } | Banner::SetAside { .. }));
    if waits {
        ui.toast = Some(viewers::text_draft::ANSWER_FIRST.to_string());
    }
    waits
}

/// The gap above the banner's row.
const BANNER_TOP: f32 = 10.0;

/// The room the banner takes above the stage when one is shown now: its height as last laid out and the gap above it,
/// else nothing. The fit-page zoom counts it back in (`docs_scroll::viewport`): the page opens at the same zoom with the
/// banner and without it, and Restore or Discard never moves it (a document that opened at 84 % was 77 % under the
/// banner, and came back to 84 % when it went).
pub fn room(ui: &viewers::Ui) -> f32 {
    banner_of(ui).map_or(0.0, |_| ui.office.banner_room)
}

/// The banner's row. Keys: `recovery`, `recovery-text`, and the buttons `recovery-keep` / `recovery-restore` /
/// `recovery-discard`.
pub fn view(banner: &Banner, name: &str, t: &Theme) -> El {
    let button = |key: &str, label: &str, press: fn(&mut State)| {
        // Enter on a focused one presses it (the document's window has no web focus).
        crate::ui::banner::pressable(
            button::button(button::keys(key), label, None, Variant::Secondary, Size::Sm, ButtonState::Enabled, t),
            move |s: &mut State, _: &mut Tx| press(s),
        )
    };
    let mut b = row()
        .key("recovery")
        .role("status")
        // Its room is told to the zoom's fit (the layout reads it before the stage's: the ribbon is above the body).
        .on_layout_tx(|s: &mut State, r: [f32; 4], tx: &mut Tx| {
            if let Some(ui) = viewers::ui(s) {
                ui.office.banner_room = r[3] + BANNER_TOP;
            }
            tx.live_only();
        })
        .mx(14.0)
        .mt(BANNER_TOP)
        .px(space::S12)
        .py(space::S9)
        .gap(space::S10)
        .center_y()
        .radius(sc::radius::PANEL)
        .fill(crate::ui::banner::tone(crate::ui::banner::Tone::Neutral, t).0)
        .child(
            kit::label("recovery-text", words(banner, name), tokens::type_::CAPTION, t.text_secondary)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        );
    match banner {
        Banner::Restored { .. } | Banner::RestoredSaved | Banner::Brought { .. } => {}
        Banner::ReadOnly { at: Some(_) } => b = b.child(button("recovery-keep", KEEP_BOTH, keep_both)),
        Banner::ReadOnly { at: None } => {}
        Banner::Offer { .. } | Banner::SetAside { .. } => {
            b = b
                .child(button("recovery-restore", RESTORE, restore_press))
                .child(button("recovery-discard", DISCARD, discard_press));
        }
    }
    b
}

/// The banner of the open live document, for its ribbon (`viewers::office::ribbon_of`). `None`: nothing to say.
pub fn row_of(ui: &viewers::Ui, t: &Theme) -> Option<El> {
    ui.office.edit.as_ref()?;
    let banner = banner_of(ui)?;
    Some(view(&banner, &ui.file.name, t))
}

/// What the Restore button says when the kept editing could not be opened.
pub const NOT_RESTORED: &str = concat!("Couldn't restore those changes. They are still kept on ", beebeeb_engine::device_word!(), ".");

fn restore_press(s: &mut State) {
    restore_now(s);
}

fn restore_now(s: &mut State) -> bool {
    let Some(ui) = viewers::ui(s) else { return false };
    if ui.has_text_offer() {
        return ui.restore_text();
    }
    let (source, id) = ui.edit_source();
    let id = id.to_string();
    let restored = source.restore(&id);
    let unsent = restored && source.unsent_save(&id).is_some();
    if restored {
        if let Some(edit) = ui.office.edit.as_mut() {
            edit.restore_asked = true;
            // The line speaks of a waiting save only while it is this document's.
            if !unsent {
                edit.queued = None;
                edit.uploading = false;
                edit.only_here = false;
            }
        }
        // The offer is answered: what shows next is what the editor says of the restored document.
        ui.office.recovery = None;
        ui.set_aside = false;
    } else {
        ui.toast = Some(NOT_RESTORED.to_string());
    }
    restored
}

fn discard_press(s: &mut State) {
    if let Some(ui) = viewers::ui(s) {
        let (source, id) = ui.edit_source();
        let id = id.to_string();
        source.discard_unsaved(&id, "banner");
        ui.office.recovery = None;
        ui.end_text_offer();
        ui.set_aside = false;
    }
}

/// Save the restored copy: the Keep both path.
fn keep_both(s: &mut State) {
    if let Some(ui) = viewers::ui(s) {
        ui.resolve(Keep::Both);
    }
}

/// The session gate opened (an unlock, a sign-in, a start with a session open): say what this PC kept, once. The
/// list is the window's source's (`ViewerSource::recovery_pending`); nothing is kept: no notice. Files says how
/// many files (its toast); an open file says it too, with its name when it is the one. Opening such a file offers
/// Restore and Discard ([`Banner::Offer`]).
pub fn on_unlocked(s: &mut State, tx: &mut Tx) {
    let mut pending = viewers::office_over::recovery_pending(s);
    // The document a lock of the screen held open is still in its editing session: its text is in the editor, and the
    // copy kept for it is that session's own (the snapshot, the lock's last text), gone with a save or a discard.
    // Nothing was set aside, so nothing is said about it (a vault lock closes the document: its copy is announced).
    // A text's editor keeps what was typed at every lock.
    if let Some(ui) = viewers::ui(s)
        && ((ui.take_kept_over_lock() && ui.office.edit.is_some()) || ui.editor.is_some())
    {
        let open = ui.file.id.clone();
        pending.retain(|(id, _)| *id != open);
    }
    if pending.is_empty() {
        return;
    }
    // One whose file is not here any more is offered nowhere: it becomes a file.
    viewers::office_over::drafts_go_home(s, pending.iter().map(|(id, _)| id.clone()).collect());
    let count = pending.len();
    if let Some(ui) = viewers::ui(s) {
        let open = (count == 1 && pending[0].0 == ui.file.id).then(|| ui.file.name.clone());
        ui.toast = unlocked_words(count, open.as_deref().filter(|name| !name.is_empty()));
    }
    s.show_toast(Toast::KeptEdits(u16::try_from(count).unwrap_or(u16::MAX)), tx);
}
