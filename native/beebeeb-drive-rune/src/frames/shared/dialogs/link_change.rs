//! The card of Change expiry and Password on a link (DW-0511), and Change expiry on a file request.
//!
//! Expiry: Day, Week, Month or Never, as Files' Share dialog words them; one press sends the change and closes the
//! card (an answer Beebeeb refused is said over the lists, by the source's notice). Password: a secure field (set or
//! change; Remove password, for a link that has one, takes it off; Save waits for the shortest password core takes).
//! The field is wiped when the card closes, however it closes, and the window is kept out of screen captures while it
//! shows ([`shows_secret`], checked in `shell::host`).
//!
//! Must not: draw, log or keep a typed password beyond the press that sends it.

use super::kit::{self, Field};
use super::{Dialog, dismiss};
use crate::State;
use crate::frames::files::actions_data::LinkExpiry;
use crate::frames::shared::parts::controls::{ButtonKind, ButtonSize, button_keyed, button_md};
use crate::frames::shared::SharedUi;
use crate::frames::shared::source::{LinkEdit, Notice};
use crate::theme::tokens::Theme;
use beebeeb_engine::app::share_link_api::MIN_PASSPHRASE_LEN;
use rune::{El, Tx, col, row};
use zeroize::Zeroizing;

/// The password field's key.
pub const LINK_PASSWORD_INPUT: &str = "link-password-input";
const WIDTH: f32 = 420.0;

/// Is the link password field on screen? The window is then kept out of screen captures (`shell::host` checks the
/// same dialog).
#[allow(dead_code)]
pub fn shows_secret(s: &State) -> bool {
    matches!(s.frames.shared.dialog, Some(Dialog::LinkPassword { .. }))
}

/// The hours a choice stands for (`None`: never).
fn hours(choice: LinkExpiry) -> Option<u32> {
    match choice {
        LinkExpiry::Day => Some(24),
        LinkExpiry::Week => Some(24 * 7),
        LinkExpiry::Month => Some(24 * 30),
        LinkExpiry::Never => None,
    }
}

/// The card of a `LinkExpiry` or `LinkPassword` dialog.
pub(super) fn card(s: &State, dialog: &Dialog, t: &Theme) -> El {
    match dialog {
        Dialog::LinkPassword { has_password, .. } => password_card(s, *has_password, t),
        _ => expiry_card(t),
    }
}

type Choose = fn(&mut State, &mut Tx);

fn expiry_card(t: &Theme) -> El {
    let choices: [(LinkExpiry, Choose); 4] = [
        (LinkExpiry::Day, |s, _| choose(s, LinkExpiry::Day)),
        (LinkExpiry::Week, |s, _| choose(s, LinkExpiry::Week)),
        (LinkExpiry::Month, |s, _| choose(s, LinkExpiry::Month)),
        (LinkExpiry::Never, |s, _| choose(s, LinkExpiry::Never)),
    ];
    let mut list = col().key("expiry-choices").gap(crate::theme::scale::space::S6).w_full();
    for (choice, press) in choices {
        let words = choice.choice();
        list = list.child(
            button_keyed(
                format!("expiry-{}", words.replace(' ', "-").to_lowercase()),
                words,
                ButtonKind::Outline,
                ButtonSize::Medium,
                None,
                t,
            )
            .w_full()
            .on_press_tx(press),
        );
    }
    let foot = row().center_y().justify_end().child(
        button_md("Cancel", ButtonKind::Outline, None, t)
            .autofocus()
            .on_press_tx(dismiss),
    );
    kit::card("link-change", WIDTH, Some(kit::title("Change expiry", t)), vec![list], foot, t)
}

fn password_card(s: &State, has_password: bool, t: &Theme) -> El {
    let title = if has_password { "Change password" } else { "Add a password" };
    let edit = &s.frames.shared.fields.link_password;
    let hint = format!("At least {MIN_PASSPHRASE_LEN} characters");
    let field = kit::field(
        &Field {
            key: "field-0",
            label: "Password for the link",
            placeholder: &hint,
            input_key: LINK_PASSWORD_INPUT,
            inner_w: WIDTH - 48.0 - 24.0,
        },
        edit,
        |s: &mut State| &mut s.frames.shared.fields.link_password,
        |input| input.autofocus().on_submit(|s: &mut State, _tx: &mut Tx| save(s)),
        t,
    );
    let note = crate::ui::kit::label(
        "link-password-note",
        "Anyone with the link needs it to open the file.",
        kit::NOTE,
        t.text_secondary,
    )
    .w_full();
    let ready = long_enough(&edit.text);
    let save_btn = if ready {
        button_keyed("btn-save-password".into(), "Save", ButtonKind::Amber, ButtonSize::Medium, None, t)
            .on_press_tx(|s: &mut State, _tx: &mut Tx| save(s))
    } else {
        button_keyed("btn-save-password".into(), "Save", ButtonKind::Outline, ButtonSize::Medium, None, t)
    };
    let mut buttons = vec![save_btn, button_md("Cancel", ButtonKind::Outline, None, t).on_press_tx(dismiss)];
    if has_password {
        let remove = button_keyed(
            "btn-remove-password".into(),
            "Remove password",
            ButtonKind::GhostDanger,
            ButtonSize::Medium,
            None,
            t,
        )
        .on_press_tx(|s: &mut State, _tx: &mut Tx| remove(s));
        buttons.insert(0, remove);
    }
    let foot = row().center_y().justify_end().children(buttons);
    kit::card("link-change", WIDTH, Some(kit::title(title, t)), vec![note, field], foot, t)
}

/// Whether a link takes this password.
fn long_enough(typed: &str) -> bool {
    typed.trim().chars().count() >= MIN_PASSPHRASE_LEN
}

/// Send what is typed as the link's password; the field is wiped at once and the card closes.
fn save(s: &mut State) {
    let Some(Dialog::LinkPassword { share_id, .. }) = s.frames.shared.dialog.clone() else {
        return;
    };
    let ui = &mut s.frames.shared;
    let typed = Zeroizing::new(ui.fields.link_password.text.clone());
    if !long_enough(&typed) {
        return;
    }
    let sent = ui.source.change_link(&share_id, LinkEdit::Password(Some(typed)));
    done(ui, sent);
}

/// Take the password off the link.
fn remove(s: &mut State) {
    let Some(Dialog::LinkPassword { share_id, .. }) = s.frames.shared.dialog.clone() else {
        return;
    };
    let ui = &mut s.frames.shared;
    let sent = ui.source.change_link(&share_id, LinkEdit::Password(None));
    done(ui, sent);
}

/// Send the new expiry for the open dialog's row, and close the card.
fn choose(s: &mut State, choice: LinkExpiry) {
    let Some(Dialog::LinkExpiry { share_id }) = s.frames.shared.dialog.clone() else {
        return;
    };
    let ui = &mut s.frames.shared;
    // A link row changes its link; a request row changes its request.
    let sent = if ui.source.links().iter().any(|l| l.id == share_id) {
        ui.source.change_link(&share_id, LinkEdit::Expiry(hours(choice)))
    } else {
        ui.source.change_request_expiry(&share_id, hours(choice))
    };
    done(ui, sent);
}

/// Close the card. A change that was not sent (its row went while the card was open, or its last change is still on
/// its way) is said over the lists; one that was takes the words about an earlier change away.
fn done(ui: &mut SharedUi, sent: bool) {
    ui.close_dialog();
    ui.notice = (!sent).then_some(Notice::ChangeRefused);
}
