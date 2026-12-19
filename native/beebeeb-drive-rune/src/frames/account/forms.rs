//! Name, email and password (DW-A64 to DW-A68): the pages under Account and Security that
//! change who the account says it is and how it gets in.
//!
//! The current password goes into `AccountSource::step_up` and nowhere else; what comes back
//! is an opaque confirmation that the guarded call consumes.

use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::account_form::{self as fm, Field};
use crate::ui::account_set::{self as set, Look, Size};
use crate::ui::au::{self, Keys, Tone};
use crate::ui::button::{self, ButtonState, Variant};
use crate::ui::kit;
use crate::ui::settings_grid::{self as sg, buttons_under, group, page, row, Back, End, Header, Row};
use crate::State;
use rune::tok::Family;
use rune::{Color, El, Icon, TextEdit, TextStyle};

use super::form::{self, Form, Problem};
use super::source::{AccountSource, CallKind, NameAnswer, NameWhy, Password, Purpose, Refused};
use super::{icons, AccountUi};

/// A 28 pt button of a form's foot, and whether it has a drawn border.
pub(super) fn button(index: usize, label: &str, look: Look, dimmed: bool, t: &Theme) -> (El, bool) {
    (
        set::button(&format!("btn-{index}"), label, None, look, Size::Medium, dimmed, t),
        look == Look::Plain,
    )
}

pub(super) fn refused(why: Refused) -> Problem {
    match why {
        Refused::WrongPassword | Refused::NotConfirmed => Problem::WrongPassword,
        Refused::Locked => Problem::Locked,
        Refused::Offline => Problem::Offline,
        // Beebeeb's own refusal of the new password (the same as now, too weak, found in a breach): said in words. The
        // check on this PC before the press stays `Weak` (the strength meter says why).
        Refused::Weak => Problem::NotAccepted,
        Refused::Unconfirmed => Problem::Unconfirmed,
    }
}

pub(super) const OFFLINE: &str = "Beebeeb can't be reached. Nothing was changed.";
/// Change email while its code is being sent (this press, or one from an earlier visit).
pub(super) const STILL_SENDING: &str = "A code is still being sent. Wait for it to finish.";
/// A code confirm whose call is still out.
pub(super) const STILL_OUT: &str = "Your earlier request is still being made. Wait for it to finish.";
/// Beebeeb did not take the new password, whichever of its reasons (the same as now, too weak, found in a breach).
pub(super) const NOT_ACCEPTED: &str =
    "Beebeeb did not accept the new password. Nothing was changed. Choose a different one.";
/// A password change that may have been made (review of desktop#423, P2 #9): never "nothing was changed".
pub(super) const UNCONFIRMED: &str =
    "We couldn't confirm the change. Try signing in with your new password; if that fails, use your old one.";

fn go_account(s: &mut State) {
    super::go(s, "DW-A51");
}

fn go_security(s: &mut State) {
    super::go(s, "DW-A52");
}

fn go_email(s: &mut State) {
    super::go(s, "DW-A65");
}

/// A button of a form's foot on the settings kit. The keys stay `btn-0` (the way out) and `btn-1` (the action).
fn btn(index: usize, label: &str, variant: Variant, state: ButtonState, t: &Theme) -> El {
    button::button(
        button::keys(&format!("btn-{index}")),
        label,
        None,
        variant,
        button::Size::Md,
        state,
        t,
    )
}

/// The field at the end of a row. `frozen`: a call is out, the typing goes to `sink` and the field takes no focus.
fn input(
    index: usize,
    spec: &Field<'_>,
    edit: &TextEdit,
    own: fn(&mut State) -> &mut TextEdit,
    frozen: bool,
    t: &Theme,
) -> El {
    let field = fm::bare_field(
        index,
        spec,
        edit,
        move |s: &mut State| {
            if frozen {
                &mut s.account.form.sink
            } else {
                own(s)
            }
        },
        t,
    );
    if frozen {
        field.disabled(true).focusable(false)
    } else {
        field
    }
}

/// A row of a form that ends with its field. The frames draw it 44 high, or 52 with words under the title.
fn field_row(key: &str, icon: &'static Icon, title: &str, description: Option<&str>, end: End, t: &Theme) -> El {
    let short = description.is_none();
    let mut r = Row::new(icon, title, end);
    if let Some(d) = description {
        r = r.description(d);
    }
    let r = row(key, r, t);
    if short {
        r.h(sg::grid::ROW_H_SHORT)
    } else {
        r
    }
}

/// What a form says under its card, at 16: in the error's ink when it is one (`field-<N>-msg`).
fn said(key: &str, words: &str, error: bool, t: &Theme) -> El {
    kit::label(
        key,
        words,
        sg::grid::ROW_DESC,
        if error { au::red_text(t) } else { t.text_tertiary },
    )
    .role(if error { "alert" } else { "note" })
    .wrap()
    .w_full()
    .min_h(17.0)
    .px(sg::grid::GROUP_INSET)
    .mt(sg::grid::CARD_TO_NOTE)
}

/// Name (DW-A64): one name for every product. Enter saves, Esc cancels. Save waits for a name that is not the one
/// Beebeeb has.
pub fn name(f: &Form, t: &Theme) -> El {
    let message = match f.problem {
        Some(Problem::EmptyName) => Some("A name can't be empty."),
        Some(Problem::Offline) => Some(OFFLINE),
        Some(Problem::NameRefused) => Some("Beebeeb did not take the new name. Nothing was changed."),
        _ => None,
    };
    let changed = f.name.text.trim() != f.name_was;
    let busy = f.saving_name;
    // While the name is out the page takes no press (a second save, a way out): nothing is drawn as saved before
    // Beebeeb answered, and its answer finds the page it is for.
    let mut cancel = btn(
        0,
        "Cancel",
        Variant::Secondary,
        if busy {
            ButtonState::Disabled
        } else {
            ButtonState::Enabled
        },
        t,
    );
    let mut save = btn(
        1,
        "Save",
        Variant::Primary,
        if busy {
            ButtonState::Busy
        } else if changed {
            ButtonState::Enabled
        } else {
            ButtonState::Disabled
        },
        t,
    );
    if !busy {
        cancel = cancel.on_press(go_account);
    }
    if !busy && changed {
        save = save.default_button().on_press(super::act(save_name));
    }
    let field = input(
        0,
        &Field {
            label: "Name",
            message,
            error: message.is_some(),
            input_key: form::NAME_KEY,
            ..Field::default()
        },
        &f.name,
        |s| &mut s.account.form.name,
        false,
        t,
    );
    let mut card = group(
        "group-name-name",
        None,
        vec![field_row(
            "row-name-name",
            &ic::PEOPLE,
            "Name",
            None,
            End::Field(field),
            t,
        )],
        None,
        t,
    );
    if let Some(message) = message {
        card = card.child(said("field-0-msg", message, true, t));
    }
    page(
        Header::new("Name")
            .description("Shown to people you share with, in every Beebeeb app.")
            .back(Back {
                label: "Account",
                go: go_account,
            }),
        vec![card, buttons_under("buttons-name", save, vec![cancel], t)],
        t,
    )
}

fn save_name(ui: &mut AccountUi) -> Option<&'static str> {
    let name = ui.form.name.text.trim();
    if name == ui.form.name_was {
        // Nothing changed: Save is off, and a press that gets here sends nothing.
        return None;
    }
    if name.is_empty() || name.chars().count() > 64 {
        ui.form.problem = Some(Problem::EmptyName);
        return None;
    }
    match ui.source.as_deref_mut()?.save_name(name) {
        NameAnswer::Saved => Some("DW-A51"),
        NameAnswer::NotSaved(why) => {
            ui.form.problem = Some(not_saved(why));
            None
        }
        // The answer is taken in by the window's poll (`take_in_name`).
        NameAnswer::Pending => {
            ui.form.problem = None;
            ui.form.saving_name = true;
            None
        }
    }
}

fn not_saved(why: NameWhy) -> Problem {
    match why {
        NameWhy::Offline => Problem::Offline,
        NameWhy::Refused => Problem::NameRefused,
    }
}

/// The poll's side of a save that was `Pending`: what Beebeeb answered, when it has. `Some(frame)`: the save
/// worked and the page goes back to Account. The answer settles the page only while the Name page still shows.
pub(super) fn take_in_name(ui: &mut AccountUi) -> Option<&'static str> {
    if !ui.form.saving_name {
        return None;
    }
    let answer = ui.source.as_deref_mut()?.name_result()?;
    ui.form.saving_name = false;
    let showing = ui.pane == super::Pane::Name;
    match answer {
        NameAnswer::Saved => showing.then_some("DW-A51"),
        NameAnswer::NotSaved(why) => {
            if showing {
                ui.form.problem = Some(not_saved(why));
            }
            None
        }
        NameAnswer::Pending => {
            ui.form.saving_name = true;
            None
        }
    }
}

/// Change email (DW-A65): the new address, and the password to confirm it is the person. While its code is being sent
/// (this visit's press, or one from an earlier visit) the fields are frozen, Send code is off and the first button
/// leaves the page: its answer is that press's, and DW-A66 names the address Beebeeb sent the code to.
pub fn email(f: &Form, t: &Theme) -> El {
    let out = f.waiting == Some(CallKind::StartEmail);
    let address = match f.problem {
        _ if out => Some(STILL_SENDING),
        Some(Problem::EmailInUse) => Some("This email is already in use."),
        Some(Problem::NotAnAddress) => Some("Enter an email address."),
        Some(Problem::Offline) => Some(OFFLINE),
        _ => None,
    };
    let wrong = f.problem == Some(Problem::WrongPassword) && !out;
    let cancel = btn(
        0,
        if out { "Leave this page" } else { "Cancel" },
        Variant::Secondary,
        ButtonState::Enabled,
        t,
    )
    .on_press(go_account);
    let mut send = btn(
        1,
        "Send code",
        Variant::Primary,
        if out {
            ButtonState::Disabled
        } else {
            ButtonState::Enabled
        },
        t,
    );
    if !out {
        send = send.default_button().on_press(super::act(send_code));
    }
    let new_email = input(
        0,
        &Field {
            label: "New email",
            icon: None,
            message: address,
            error: address.is_some() && !out,
            input_key: form::EMAIL_KEY,
        },
        &f.email,
        |s| &mut s.account.form.email,
        out,
        t,
    );
    let password = input(
        1,
        &Field {
            label: "Password",
            icon: None,
            message: wrong.then_some(WRONG_PASSWORD),
            error: wrong,
            input_key: form::CURRENT_KEY,
        },
        &f.current,
        |s| &mut s.account.form.current,
        out,
        t,
    );
    let mut card = group(
        "group-email-new",
        None,
        vec![
            field_row("row-email-new", &ic::MAIL, "New email", None, End::Field(new_email), t),
            field_row(
                "row-email-password",
                &ic::PADLOCK,
                "Password",
                Some("To confirm it's you"),
                End::Field(password),
                t,
            ),
        ],
        None,
        t,
    );
    if let Some(address) = address {
        card = card.child(said("field-0-msg", address, !out, t));
    } else if wrong {
        card = card.child(said("field-1-msg", WRONG_PASSWORD, true, t));
    }
    page(
        Header::new("Change email")
            .description("We send a code to the new address. Your sign-in email changes once you enter it.")
            .back(Back {
                label: "Account",
                go: go_account,
            }),
        vec![card, buttons_under("buttons-email", send, vec![cancel], t)],
        t,
    )
}

const WRONG_PASSWORD: &str = "Incorrect password. Nothing was changed.";

fn send_code(ui: &mut AccountUi) -> Option<&'static str> {
    ui.source.as_deref()?;
    if ui.form.waiting.is_some() {
        return None;
    }
    let address = ui.form.email.text.trim().to_string();
    if !address.contains('@') {
        ui.form.problem = Some(Problem::NotAnAddress);
        form::focus(&mut ui.form, Some(form::EMAIL_KEY));
        return None;
    }
    // Every call starts through `calls::start`, which records the press the answer belongs to. The password leaves
    // the field with the press (a wiping copy for the one call); the field is empty from here on.
    let typed = zeroize::Zeroizing::new(ui.form.current.text.clone());
    ui.form.current = form::secure();
    if super::calls::start(ui, CallKind::StartEmail, &address, &typed) == super::calls::Start::NotStarted {
        // No open session: nothing was sent, and nothing else is asked (no step-up stands in).
        ui.form.problem = Some(Problem::Offline);
        form::focus(&mut ui.form, Some(form::EMAIL_KEY));
    }
    None
}

/// The words under a row of code boxes when the code was not taken.
pub(super) fn code_error(words: &str, t: &Theme) -> El {
    rune::el().key("code-msg-box").w_full().center().child(
        crate::ui::kit::label("code-msg", words, au::type_au::FIELD_MSG, au::red_text(t))
            .role("alert")
            .wrap(),
    )
}

/// What a press on "Send again" does: the email's code is sent on the source's worker (the answer settles on the
/// page; with no open session nothing is sent and the page says so); the deletion's code uses `send_again`.
fn pressing(link: El, email: bool) -> El {
    link.on_press(move |s: &mut State| {
        if email {
            if super::calls::start(&mut s.account, CallKind::ResendEmail, "", "") == super::calls::Start::NotStarted {
                s.account.form.problem = Some(Problem::Offline);
            }
            return;
        }
        if let Some(source) = s.account.source.as_deref_mut() {
            source.send_again();
        }
    })
}

/// "Didn't get it? Send again in 42 s" (DW-A81).
pub(super) fn send_again(source: &dyn AccountSource, email: bool, t: &Theme) -> El {
    // The email's code can always be sent again (Beebeeb has the route); the deletion's only where a source says so.
    let offered = email || source.can_send_again_deletion();
    if !offered {
        // Nothing sends it again: no link that does nothing.
        return rune::el().key("resend-none");
    }
    let wait = source.resend_wait();
    let link = fm::link(0, "Send again", fm::CAP, wait > 0, t);
    let link = if wait > 0 { link } else { pressing(link, email) };
    fm::resend(0, link, wait, t)
}

/// The same line on the settings kit (DW-A66): 12 pt, under the card, at 16.
fn send_again_line(source: &dyn AccountSource, t: &Theme) -> El {
    let wait = source.resend_wait();
    let style = sg::grid::ROW_DESC;
    let link = fm::link(0, "Send again", style, wait > 0, t);
    let link = if wait > 0 { link } else { pressing(link, true) };
    let mut r = rune::row()
        .key("resend-0-row")
        .w_full()
        .px(sg::grid::GROUP_INSET)
        .h(15.0)
        .items_start()
        .child(kit::label("resend-0-0", "Didn't get it?", style, t.text_tertiary).mr(3.0))
        .child(link);
    if wait > 0 {
        r = r
            .child(kit::label("resend-0-1", "in", style, t.text_tertiary).mx(3.0))
            .child(kit::label(
                "resend-0-time",
                format!("{wait} s"),
                style.family(Family::Mono),
                t.text_tertiary,
            ));
    }
    r
}

/// One box per digit of a code, 26 by 28, 4 apart, over ONE text input (`form::CODE_KEY`). The box the next digit goes
/// in shows the focus look while the input has the keyboard.
const CODE_DIGIT: TextStyle = TextStyle::new(14.0, 500.0).lh(18.0);

fn code_boxes(count: usize, edit: &TextEdit, t: &Theme) -> El {
    let typed: Vec<char> = edit.text.chars().filter(char::is_ascii_digit).take(count).collect();
    let mut boxes = rune::row().key("digits").pixel_snap(false).gap(4.0);
    for i in 0..count {
        let key = format!("digit-{i}");
        let active = edit.focused && i == typed.len().min(count - 1) && typed.len() < count;
        let mut b = rune::el()
            .key(key.clone())
            .a11y_hidden()
            .size(26.0, 28.0)
            .radius(6.0)
            .center();
        b = if active {
            b.fill(t.card)
                .box_shadow(kit::ring(3.0, t.accent.alpha(0.40)))
                .box_shadow(rune::Shadow {
                    spread: 1.0,
                    color: t.accent_deep,
                    inset: true,
                    ..rune::Shadow::default()
                })
        } else {
            b.fill(t.field).box_shadow(kit::ring_inset(t.separator))
        };
        if let Some(ch) = typed.get(i) {
            let digit = ch.to_string();
            kit::note_text(
                &format!("{key}-text"),
                &format!("{key}-text-box"),
                &digit,
                CODE_DIGIT,
                t.text,
            );
            b = b.child(
                rune::el()
                    .key(format!("{key}-text-box"))
                    .child(rune::text(digit).secure().revealed(true).font(CODE_DIGIT).color(t.text)),
            );
        }
        boxes = boxes.child(b);
    }
    let input = rune::text_input(edit, CODE_DIGIT)
        .key(form::CODE_KEY)
        .label("8-digit code")
        .single_line()
        .color(Color::TRANSPARENT)
        .caret(Color::TRANSPARENT, Color::TRANSPARENT)
        .on_edit(|s: &mut State| &mut s.account.form.code)
        // Esc in a field is the page's Esc (cancel, go back): the field does not keep it.
        .on_input_key(|s: &mut State, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
            ev.key == rune::Key::Escape && crate::frames::account::on_key(s, ev, tx)
        })
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    rune::el()
        .key("secure-code")
        .pixel_snap(false)
        .child(rune::el().pixel_snap(false).child(boxes).child(input))
}

/// Check your new address (DW-A66): the 8-digit code. Digits can be pasted.
pub fn email_code(source: &dyn AccountSource, f: &Form, t: &Theme) -> El {
    let complete = form::code(f, 8).len() == 8;
    // The address Beebeeb sent the code to (its own word), never what a field holds now.
    let sent_to = match source.email_code_sent_to() {
        Some(address) => format!("We sent an 8-digit code to {address}."),
        None => "We sent an 8-digit code to your new address.".to_string(),
    };
    let back = btn(0, "Back", Variant::Secondary, ButtonState::Enabled, t).on_press(go_email);
    let mut confirm = btn(
        1,
        "Confirm",
        Variant::Primary,
        if complete {
            ButtonState::Enabled
        } else {
            ButtonState::Disabled
        },
        t,
    );
    if complete {
        confirm = confirm.default_button().on_press(super::act(confirm_email));
    }
    let words = match f.problem {
        None => None,
        Some(Problem::Offline) => Some(OFFLINE.to_string()),
        // The wait counts down on the source's clock; at 0 there is nothing left to say.
        Some(Problem::ResendWait) => {
            let wait = source.resend_wait();
            (wait > 0).then(|| format!("Wait {wait} s before asking again."))
        }
        Some(Problem::ResendLimit) => Some("No more codes for this change. Start again.".to_string()),
        Some(Problem::StillOut) if f.waiting == Some(CallKind::ResendEmail) => Some(STILL_SENDING.to_string()),
        Some(Problem::StillOut) => Some("Your code is still being checked. Wait for it to finish.".to_string()),
        Some(_) => Some("That code is wrong or has expired. Check it, or send a new one.".to_string()),
    };
    let mut card = group(
        "group-email-code",
        None,
        vec![field_row(
            "row-email-code",
            &ic::MAIL,
            "8-digit code",
            None,
            End::Code(code_boxes(8, &f.code, t)),
            t,
        )],
        None,
        t,
    );
    let has_words = words.is_some();
    if let Some(words) = words {
        card = card.child(said("code-msg", &words, true, t));
    }
    card = card.child(send_again_line(source, t).mt(if has_words { 6.0 } else { sg::grid::CARD_TO_NOTE }));
    page(
        Header::new("Check your new address").description(&sent_to).back(Back {
            label: "Change email",
            go: go_email,
        }),
        vec![card, buttons_under("buttons-email-code", confirm, vec![back], t)],
        t,
    )
}

fn confirm_email(ui: &mut AccountUi) -> Option<&'static str> {
    let code = form::code(&ui.form, 8);
    if ui.form.waiting.is_none()
        && super::calls::start(ui, CallKind::ConfirmEmail, &code, "") == super::calls::Start::NotStarted
    {
        ui.form.problem = Some(Problem::Offline);
    }
    None
}

/// Change password (DW-A67), and the same page after a wrong current password (DW-A68: the
/// new password is kept, only the current one is retyped).
/// What the Change password page says while a change is out (from this visit or an earlier one).
pub(super) const CHANGING: &str = "A password change is still being made. Wait for it to finish.";

/// A change that finished while the person was on another page.
pub(super) const CHANGED_AWAY: &str =
    "Your password was changed while you were away. Use the new one the next time you sign in.";

/// The strength line under the new password: four bars of 36, 4 apart, `bars` of them green, and what core says.
fn strength_line(bars: usize, says: &str, t: &Theme) -> El {
    let key = "field-1-strength";
    let mut r = rune::row()
        .key(format!("{key}-row"))
        .role("status")
        .label(says)
        .w_full()
        .h(17.0)
        .px(sg::grid::GROUP_INSET)
        .mt(sg::grid::CARD_TO_NOTE)
        .gap(4.0)
        .center_y();
    for j in 0..4 {
        r = r.child(
            rune::el()
                .key(format!("{key}-{j}"))
                .a11y_hidden()
                .w(36.0)
                .h(3.0)
                .radius(1.5)
                .fill(if j < bars { t.green } else { t.separator }),
        );
    }
    r.child(
        kit::label(key, says, sg::grid::ROW_DESC, t.text_tertiary)
            .a11y_hidden()
            .ml(4.0),
    )
}

pub fn password(source: &dyn AccountSource, f: &Form, t: &Theme) -> El {
    let out = f.waiting == Some(CallKind::ChangePassword);
    let current = match f.problem {
        _ if out => Some(CHANGING),
        Some(Problem::WrongPassword) => Some("Current password is incorrect. Nothing was changed."),
        Some(Problem::Locked) => Some("Unlock first, then change your password."),
        Some(Problem::Offline) => Some(OFFLINE),
        Some(Problem::Unconfirmed) => Some(UNCONFIRMED),
        Some(Problem::Changed) => Some(CHANGED_AWAY),
        _ => None,
    };
    let weak = matches!(f.problem, Some(Problem::Weak | Problem::NotAccepted));
    let not_accepted = (f.problem == Some(Problem::NotAccepted)).then_some(NOT_ACCEPTED);
    let mismatch = f.problem == Some(Problem::Mismatch);
    let current_error = current.is_some() && !out && f.problem != Some(Problem::Changed);
    // While a change is out (from this visit or an earlier one) nothing is drawn as changed before Beebeeb answered:
    // the fields are frozen and Change is off. The first button leaves the page and says so; it does not cancel the
    // change. An answer that lands after the person left is said wherever they are (`late`), and here in full.
    let cancel = btn(
        0,
        if out { "Leave this page" } else { "Cancel" },
        Variant::Secondary,
        ButtonState::Enabled,
        t,
    )
    .on_press(go_security);
    let mut change = btn(
        1,
        "Change password",
        Variant::Primary,
        if out {
            ButtonState::Disabled
        } else {
            ButtonState::Enabled
        },
        t,
    );
    if !out {
        change = change.default_button().on_press(super::act(change_password));
    }
    let current_field = input(
        0,
        &Field {
            label: "Current password",
            icon: None,
            message: current,
            error: current_error,
            input_key: form::CURRENT_KEY,
        },
        &f.current,
        |s| &mut s.account.form.current,
        out,
        t,
    );
    let new_field = input(
        1,
        &Field {
            label: "New password",
            icon: None,
            message: not_accepted,
            error: weak,
            input_key: form::NEW_KEY,
        },
        &f.new,
        |s| &mut s.account.form.new,
        out,
        t,
    );
    let again_field = input(
        2,
        &Field {
            label: "New password again",
            icon: None,
            message: mismatch.then_some("Passwords do not match"),
            error: mismatch,
            input_key: form::AGAIN_KEY,
        },
        &f.again,
        |s| &mut s.account.form.again,
        out,
        t,
    );
    let mut card = group(
        "group-password",
        None,
        vec![
            field_row(
                "row-password-current",
                &ic::PADLOCK,
                "Current password",
                None,
                End::Field(current_field),
                t,
            ),
            field_row(
                "row-password-new",
                &ic::KEY,
                "New password",
                None,
                End::Field(new_field),
                t,
            ),
            field_row(
                "row-password-again",
                &ic::KEY,
                "New password again",
                None,
                End::Field(again_field),
                t,
            ),
        ],
        None,
        t,
    );
    // One line under the card: what went wrong, else how strong the new password is (read after it was typed).
    let line = if let Some(words) = current {
        Some(said("field-0-msg", words, current_error, t))
    } else if let Some(words) = not_accepted {
        Some(said("field-1-msg", words, true, t))
    } else if mismatch {
        Some(said("field-2-msg", "Passwords do not match", true, t))
    } else if !f.new.text.is_empty() {
        let strength = source.password_strength(&Password::from_field(&f.new.text));
        // An accepted password says one word ("Strong"): the page's description already says the rule.
        let says = if strength.accepted() {
            strength.says().split('.').next().unwrap_or_default()
        } else {
            strength.says()
        };
        Some(strength_line(strength.bars(), says, t))
    } else {
        None
    };
    // The frames put the notice 36 under the card when a line is there (8 + 17 + 11).
    let gap = if line.is_some() { -13.0 } else { 0.0 };
    if let Some(line) = line {
        card = card.child(line);
    }
    let mut keys = Keys::new();
    page(
        Header::new("Change password")
            .description("At least 12 characters. It is checked against known leaks.")
            .back(Back {
                label: "Security",
                go: go_security,
            }),
        vec![
            card,
            au::banner_spaced(
                &mut keys,
                Tone::Neutral,
                &icons::PADLOCK,
                Some("Your data stays encrypted as it is"),
                Some(
                    "Devices that never unlocked your data are signed out. The others stay signed in and get an alert.",
                ),
                false,
                au::BannerSpacing::SETTINGS,
                t,
            )
            .mt(gap),
            buttons_under("buttons-password", change, vec![cancel], t),
        ],
        t,
    )
}

fn change_password(ui: &mut AccountUi) -> Option<&'static str> {
    if ui.form.waiting.is_some() {
        return None;
    }
    let source = ui.source.as_deref_mut()?;
    // A change from an earlier visit of this page is still out: this press is refused with nothing sent, and the
    // page shows that wait. Its answer is that change's, and is drawn as that (never as a second press's).
    if let Some(mark) = source.call_mark(CallKind::ChangePassword).filter(|mark| mark.out) {
        ui.form.waiting_serial = mark.serial;
        ui.form.waiting = Some(CallKind::ChangePassword);
        ui.form.problem = None;
        return None;
    }
    let f = &mut ui.form;
    // The new password first: a wrong current password must not be asked twice for a typo.
    if !source.password_strength(&Password::from_field(&f.new.text)).accepted() {
        f.problem = Some(Problem::Weak);
        form::focus(f, Some(form::NEW_KEY));
        return None;
    }
    if f.new.text != f.again.text {
        f.problem = Some(Problem::Mismatch);
        form::focus(f, Some(form::AGAIN_KEY));
        return None;
    }
    let stepped = source.step_up(Password::from_field(&f.current.text), Purpose::ChangePassword);
    let outcome = match stepped {
        Ok(confirmation) => {
            // A source that asks Beebeeb on a worker takes the change here: the page waits for its answer
            // (`calls::settle`). One that answers at once is asked as before.
            let new = zeroize::Zeroizing::new(f.new.text.clone());
            if super::calls::start(ui, CallKind::ChangePassword, &new, "") != super::calls::Start::NotStarted {
                return None;
            }
            let (Some(source), f) = (ui.source.as_deref_mut(), &mut ui.form) else {
                return None;
            };
            source.change_password(confirmation, Password::from_field(&f.new.text))
        }
        Err(why) => Err(why),
    };
    let f = &mut ui.form;
    match outcome {
        Ok(()) => Some("DW-A52"),
        Err(why) => {
            // DW-A68: the new password is kept, only the current one is retyped.
            f.problem = Some(refused(why));
            f.current = rune::TextEdit::new("").secure();
            form::focus(f, Some(form::CURRENT_KEY));
            None
        }
    }
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
