//! Delete the account (DW-A58, DW-A80 to DW-A83): four steps on the settings kit of variant A
//! (`design/desktop-settings-2026-12/A-delete-*`): what goes, the time to undo, the password; the second factor; the
//! email link; the schedule and how to undo it; and the screen that says the undo worked. Words and server calls are
//! the ones of today; the page is `settings_grid::page` with its back button, the steps line, groups of rows, and the
//! buttons under the card (the main one last on macOS, first on Windows).
//!
//! The password goes into the OPAQUE step-up; its confirmation waits in the form between step
//! 1 and step 2 and is consumed by `request_deletion`. Nothing is scheduled until the link in
//! the email is used.
//!
//! Flagged deviations from the board (`FRAMES.md`): Cancel deletion (DW-A81) and Undo deletion
//! (DW-A82) ask the account password first, in the skin's dialog over the page, because core and the
//! server require the step-up for a signed-in cancel (D-P40-11). The time to undo is Beebeeb's
//! (the date the source names), never a length of time written here.
//!
//! A press that needs Beebeeb goes to the source ([`AccountSource::deletion_call`]) and the page waits for the answer
//! ([`settle`], from the window's poll): meanwhile its button is dimmed, its field takes nothing, and a dialog over the
//! page stays until the answer. A page that is left drops the wait; the source says what still matters.
//!
//! States: Offline is the grey notice at the top and the page stays readable; a wrong password or code is said under
//! the field, in the error's ink. Loading and error of the page itself are `state_pane`'s (the lane's `mod.rs`):
//! this page is drawn only when the source answers.

use crate::theme::icons_settings as ic;
use crate::theme::tokens::{red_text, Theme};
use crate::ui::account_form::{self as fm, Field};
use crate::ui::account_set::Look;
use crate::ui::au::{self, ButtonKind, ButtonSize, ButtonState, Keys, Tone};
use crate::ui::kit;
use crate::ui::settings_grid::{self as grid, Back, End, Header, Notice, NoticeTone};
use crate::State;
use rune::{col, row, Cx, El};

use super::form::{self, Form, Problem};
use super::forms::{button, code_error, refused, send_again};
use super::source::{
    AccountSource, CodeRefused, Deletion, DeletionAnswered, DeletionCall, DeletionRefused, DeletionStarted, Password,
    Refused, StepUp,
};
use super::{icons, AccountUi, Dialog, Pane};

pub fn pane(pane: Pane, source: &dyn AccountSource, f: &Form, local: &Local, t: &Theme) -> El {
    let email = source.identity().email;
    let out = local.waits();
    match (pane, source.deletion()) {
        // While the link is asked for, the request has the confirmation.
        (Pane::DeleteFactor, _) if f.confirmation.is_some() || out => second_factor(source, f, out, t),
        (Pane::DeleteLink, Deletion::LinkSent) => link_sent(source, f, &email, out, t),
        (Pane::DeleteScheduled | Pane::DeleteLink, Deletion::Scheduled { on, store_renews }) => {
            scheduled(source, &on, store_renews, &email, t)
        }
        _ => what_goes(source, f, out, t),
    }
}

/// What a press on these pages waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The password of step 1.
    Password,
    /// The confirmation link.
    Link,
    /// "I've opened the link".
    LinkUsed,
    /// The password asked over the page, then the change with it.
    Ask(DeletionAsk),
}

/// What a press got: an answer that is there already is taken in; else the page waits for it ([`settle`]).
fn started(ui: &mut AccountUi, step: Step, started: DeletionStarted) -> Option<&'static str> {
    match started {
        DeletionStarted::Now(answered) => take_in(ui, step, answered),
        DeletionStarted::Later(serial) => {
            // What the page said about the press before goes with the new one.
            ui.form.problem = None;
            ui.pages.delete.out = Some((serial, step));
            None
        }
    }
}

/// An answer came (the window's poll). One no page waits for any more goes back to the source.
pub(super) fn settle(ui: &mut AccountUi, serial: u64, answered: DeletionAnswered) -> Option<&'static str> {
    match ui.pages.delete.out {
        Some((waits_for, step)) if waits_for == serial => {
            ui.pages.delete.out = None;
            take_in(ui, step, answered)
        }
        _ => {
            let left = ui.pages.delete.left.take_if(|(waits_for, _)| *waits_for == serial);
            let Some((_, ask)) = left else {
                ui.source.as_deref_mut()?.deletion_unseen(answered);
                return None;
            };
            let answered = match answered {
                // The person confirmed it with the password: leaving the page takes nothing back.
                DeletionAnswered::Password(Ok(confirmation)) => {
                    match ui.source.as_deref_mut()?.deletion_call(ask_call(ask, confirmation)) {
                        DeletionStarted::Later(serial) => {
                            ui.pages.delete.left = Some((serial, ask));
                            return None;
                        }
                        DeletionStarted::Now(answered) => answered,
                    }
                }
                answered => answered,
            };
            left_ended(ui, ask, answered)
        }
    }
}

/// How a cancel or an undo ended whose page was left.
fn left_ended(ui: &mut AccountUi, ask: DeletionAsk, answered: DeletionAnswered) -> Option<&'static str> {
    let ended = match answered {
        DeletionAnswered::Ended(ended) => ended,
        DeletionAnswered::Password(Err(why)) => Err(why),
        _ => return None,
    };
    let words = match (ask, ended) {
        (_, Ok(Deletion::None)) => {
            // The deletion's page is open again: it says so, as if it was never left.
            let here = matches!(ui.pane, Pane::DeleteLink | Pane::DeleteScheduled) && !ui.pages.delete.waits();
            return if here { ask_ended(ui, ask, Ok(Deletion::None)) } else { None };
        }
        (_, Ok(Deletion::LinkSent)) => return None,
        // NotConfirmed too: the session can have turned while the cancel was out, and it may have landed.
        (DeletionAsk::Undo, Err(Refused::Unconfirmed | Refused::NotConfirmed)) => "Undoing the deletion could not be confirmed",
        (DeletionAsk::Cancel, Err(Refused::Unconfirmed | Refused::NotConfirmed)) => "Cancelling the deletion could not be confirmed",
        (DeletionAsk::Undo, _) => "The deletion of your account was not undone",
        (DeletionAsk::Cancel, _) => "The deletion of your account was not cancelled",
    };
    ui.pages.delete.not_done = Some(words);
    None
}

/// The answer of the press `step`: the frame to show next (`None`: stay).
fn take_in(ui: &mut AccountUi, step: Step, answered: DeletionAnswered) -> Option<&'static str> {
    match (step, answered) {
        (Step::Password, DeletionAnswered::Password(answer)) => password_checked(ui, answer),
        (Step::Link, DeletionAnswered::Link(answer)) => link_asked(ui, answer),
        (Step::LinkUsed, DeletionAnswered::LinkUsed(used)) => link_looked(ui, used),
        (Step::Ask(ask), DeletionAnswered::Password(Ok(confirmation))) => ask_with(ui, ask, confirmation),
        (Step::Ask(ask), DeletionAnswered::Password(Err(why))) => ask_ended(ui, ask, Err(why)),
        (Step::Ask(ask), DeletionAnswered::Ended(answer)) => ask_ended(ui, ask, answer),
        // An answer of another shape than its press: nothing to say.
        _ => None,
    }
}

/// Where a field's typing goes: nowhere while its press is out.
fn typed_into(out: bool, own: fn(&mut State) -> &mut rune::TextEdit) -> fn(&mut State) -> &mut rune::TextEdit {
    if out {
        |s: &mut State| &mut s.account.form.sink
    } else {
        own
    }
}

/// The grey notice above the first card while Beebeeb cannot be reached; the page stays readable.
fn offline_notice(source: &dyn AccountSource, t: &Theme) -> Option<El> {
    source.offline().then(|| {
        grid::notice(
            "notice-offline",
            Notice {
                tone: NoticeTone::Grey,
                text: "Can't reach Beebeeb. What's shown here may be out of date.".into(),
                action: None,
            },
            t,
        )
    })
}

/// The steps of the flow (`.steps`): `of` bars across the column, `done` of them in ink, then "2 of 4 · Step name".
fn steps(done: usize, of: usize, label: &str, t: &Theme) -> El {
    let mut bars = row().key("steps-bars").grow(1.0).min_w(0.0).gap(8.0).center_y();
    for j in 0..of {
        bars = bars.child(
            rune::el()
                .key(format!("step-{j}"))
                .grow(1.0)
                .h(3.0)
                .radius(2.0)
                .fill(if j < done { t.text } else { t.separator }),
        );
    }
    let words = format!("{done} of {of} \u{b7} {label}");
    row()
        .key("steps")
        .role("status")
        .label(format!("Step {done} of {of}: {label}"))
        .w_full()
        .gap(20.0)
        .center_y()
        .child(bars)
        .child(kit::label("steps-label", words, grid::grid::ROW_DESC, t.text_tertiary))
}

/// A sentence under a row or a card, in the error's ink; read at once.
fn said(key: &str, words: &str, t: &Theme) -> El {
    kit::label(key.to_string(), words, grid::grid::ROW_DESC, red_text(t.dark))
        .role("alert")
        .wrap()
        .w_full()
        .px(grid::grid::GROUP_INSET)
}

/// "Back to Account" (or the step before): the page's way up.
fn up(label: &'static str, frame: &'static str) -> Back {
    // A fn pointer cannot close over the frame: one per target.
    match frame {
        "DW-A58" => Back {
            label,
            go: |s: &mut State| super::go(s, "DW-A58"),
        },
        _ => Back {
            label,
            go: |s: &mut State| super::go(s, "DW-A51"),
        },
    }
}

/// Step 1 of 4 (DW-A58): what goes, the time to undo, the password.
fn what_goes(source: &dyn AccountSource, f: &Form, out: bool, t: &Theme) -> El {
    let goes = |key: &str, icon: &'static rune::Icon, title: &str, value: &str| {
        grid::row(key, grid::Row::new(icon, title, End::Value(value.into())), t)
    };
    let message = match f.problem {
        Some(Problem::WrongPassword) => (true, "Incorrect password. Nothing was deleted."),
        Some(Problem::Offline) => (true, "Beebeeb can't be reached. Nothing was deleted."),
        Some(Problem::Locked) => (true, "Unlock first. Nothing was deleted."),
        _ => (false, "Enter your password to continue."),
    };
    let field = fm::bare_field(
        0,
        &Field {
            label: "Password",
            icon: None,
            message: None,
            error: message.0,
            input_key: form::CURRENT_KEY,
        },
        &f.current,
        typed_into(out, |s: &mut State| &mut s.account.form.current),
        t,
    );
    let mut body = Vec::new();
    body.extend(offline_notice(source, t));
    body.push(steps(1, 4, "What goes", t));
    body.push(grid::group(
        "group-goes",
        Some("What gets deleted"),
        vec![
            goes(
                "row-delete-data",
                &icons::FOLDER,
                "Every product's data",
                "Drive and Pass",
            ),
            goes("row-delete-links", &icons::LINK, "Shared links", "Stop working"),
            goes("row-delete-team", &icons::PEOPLE, "Team access", "Memberships revoked"),
            goes("row-delete-devices", &icons::DEVICE_PHONE, "Every device", "Signed out"),
        ],
        Some("Audit logs are kept for 12 months."),
        t,
    ));
    let mut password = vec![grid::row(
        "row-delete-password",
        grid::Row::new(&icons::PADLOCK, "Password", End::Field(field)).description(message.1),
        t,
    )];
    if message.0 {
        password.push(said("field-0-msg", message.1, t));
    }
    body.push(grid::group("group-password", None, password, None, t));
    // Faded and silent until a password is typed: no empty password is ever sent. And while the press is out.
    let empty = f.current.text.is_empty() || out;
    let (cancel, _) = button(0, "Cancel", Look::Plain, false, t);
    let (next, _) = button(1, "Continue", Look::Danger, empty, t);
    let next = next.label("Continue, destructive");
    let next = if empty {
        next
    } else {
        next.default_button().on_press(super::act(check_password))
    };
    body.push(grid::buttons_under(
        "buttons-delete",
        next,
        vec![cancel.on_press(|s: &mut State| super::go(s, "DW-A51"))],
        t,
    ));
    grid::page(
        Header::new("Delete your Beebeeb account?")
            .description(
                "After you confirm by email, you can still undo it until a date we show you. After that, it can't be undone.",
            )
            .back(up("Account", "DW-A51")),
        body,
        t,
    )
}

/// Checks the password by the OPAQUE step-up; the confirmation waits for step 2.
pub(super) fn check_password(ui: &mut AccountUi) -> Option<&'static str> {
    if ui.pages.delete.waits() {
        return None;
    }
    let source = ui.source.as_deref_mut()?;
    let call = DeletionCall::Password(Password::from_field(&ui.form.current.text));
    let got = source.deletion_call(call);
    started(ui, Step::Password, got)
}

/// The password of step 1 was checked.
fn password_checked(ui: &mut AccountUi, answer: Result<StepUp, Refused>) -> Option<&'static str> {
    let f = &mut ui.form;
    let source = ui.source.as_deref()?;
    match answer {
        Ok(confirmation) => {
            f.confirmation = Some(confirmation);
            // Without two-factor there is no code to ask (the server asks one only of a 2FA account, and takes
            // the request without): the password step sends the link.
            if !source.two_factor().on {
                f.code = rune::TextEdit::new("").secure().revealed(true);
                ui.pane = Pane::Delete;
                return send_link(ui);
            }
            ui.pane = Pane::DeleteFactor;
            Some("DW-A80")
        }
        Err(why) => {
            f.problem = Some(match why {
                Refused::Locked => Problem::Locked,
                Refused::Offline => Problem::Offline,
                _ => Problem::WrongPassword,
            });
            f.current = rune::TextEdit::new("").secure();
            form::focus(f, Some(form::CURRENT_KEY));
            None
        }
    }
}

/// Step 2 of 4 (DW-A80): the second factor, so a stolen password alone can't delete the account.
fn second_factor(source: &dyn AccountSource, f: &Form, out: bool, t: &Theme) -> El {
    let count = if f.backup_code { 8 } else { 6 };
    let complete = form::code(f, count).len() == count && !out;
    let (back, _) = button(0, "Back", Look::Plain, false, t);
    let (next, _) = button(1, "Continue", Look::Danger, !complete, t);
    let next = next.label("Continue, destructive");
    let next = if complete {
        next.default_button().on_press(super::act(send_link))
    } else {
        next
    };
    let other = fm::link(
        0,
        if f.backup_code {
            "Use your authenticator app"
        } else {
            "Use a backup code"
        },
        grid::grid::ROW_DESC,
        false,
        t,
    )
    .on_press(|s: &mut State| {
        let ui = &mut s.account;
        if ui.pages.delete.waits() {
            return;
        }
        let backup = !ui.form.backup_code;
        ui.form.code = rune::TextEdit::new("").secure().revealed(true);
        ui.form.backup_code = backup;
        ui.form.problem = None;
        form::focus(&mut ui.form, Some(form::CODE_KEY));
    });
    let digits = fm::digits(
        0,
        count,
        &f.code,
        form::CODE_KEY,
        if f.backup_code {
            "8-digit backup code"
        } else {
            "6-digit code"
        },
        typed_into(out, |s: &mut State| &mut s.account.form.code),
        t,
    );
    let mut body = Vec::new();
    body.extend(offline_notice(source, t));
    body.push(steps(2, 4, "Confirm it's you", t));
    let mut card = vec![grid::row(
        "row-delete-code",
        grid::Row::new(
            &icons::SHIELD,
            if f.backup_code {
                "8-digit backup code"
            } else {
                "6-digit code"
            },
            End::Code(digits),
        ),
        t,
    )];
    match f.problem {
        Some(Problem::WrongCode) => card.push(code_error("Incorrect code. Nothing was deleted.", t)),
        Some(Problem::Offline) => card.push(code_error("Beebeeb can't be reached. Nothing was deleted.", t)),
        // Anything else is said by the source over the page (a toast), or is not about this page.
        _ => {}
    }
    body.push(grid::group("group-code", None, card, None, t));
    body.push(row().key("other-way").w_full().px(grid::grid::GROUP_INSET).child(other));
    body.push(grid::buttons_under(
        "buttons-delete",
        next,
        vec![back.on_press(|s: &mut State| super::go(s, "DW-A58"))],
        t,
    ));
    grid::page(
        Header::new("Confirm it's you")
            .description(if f.backup_code {
                "Enter one of your backup codes."
            } else {
                "Enter a code from your authenticator app."
            })
            .back(up("What goes", "DW-A58")),
        body,
        t,
    )
}

/// Sends the confirmation link: the step-up's confirmation and the second factor together, from the code page, from
/// the password page (an account without two-factor) or from the notice about a store's plan over either.
pub(super) fn send_link(ui: &mut AccountUi) -> Option<&'static str> {
    if ui.pages.delete.waits() {
        return None;
    }
    let f = &mut ui.form;
    let code = form::code(f, if f.backup_code { 8 } else { 6 });
    let source = ui.source.as_deref_mut()?;
    let Some(confirmation) = f.confirmation.take() else {
        // The proof of the password was used: step 1 again.
        return Some("DW-A58");
    };
    let known = ui.pages.delete.word_of(&source.identity().email);
    let got = source.deletion_call(DeletionCall::Link {
        confirmation,
        code: &code,
        store_renewal_known: known,
    });
    started(ui, Step::Link, got)
}

/// The link was asked for.
fn link_asked(ui: &mut AccountUi, answer: Result<(), DeletionRefused>) -> Option<&'static str> {
    let f = &mut ui.form;
    let source = ui.source.as_deref()?;
    match answer {
        Ok(()) => Some("DW-A81"),
        Err(not_asked) => match not_asked.confirmation {
            // Told first: the notice opens over the page, and what was typed stays for "I know, go on".
            Some(confirmation) if not_asked.why == CodeRefused::StoreRenews => {
                f.confirmation = Some(confirmation);
                f.problem = None;
                form::focus(f, None);
                ui.dialog = Some(Dialog::StoreRenewal);
                None
            }
            // Nothing was reached from the notice: it stays and says so, and the same press tries again.
            Some(confirmation) if not_asked.why == CodeRefused::Offline && ui.dialog == Some(Dialog::StoreRenewal) => {
                f.confirmation = Some(confirmation);
                f.problem = Some(Problem::Offline);
                None
            }
            // Beebeeb wants a code after all (what we know of the account was stale): ask for it.
            Some(confirmation) if ui.pane == Pane::Delete && not_asked.why == CodeRefused::Wrong => {
                f.confirmation = Some(confirmation);
                Some("DW-A80")
            }
            // No code was asked: the password page says why (or the source does, over it), and takes the password again.
            Some(_) if ui.pane == Pane::Delete => {
                ui.dialog = None;
                f.problem = (not_asked.why == CodeRefused::Offline).then_some(Problem::Offline);
                f.current = form::secure();
                form::focus(f, Some(form::CURRENT_KEY));
                None
            }
            // The proof of the password still stands: only the code is retyped.
            Some(confirmation) => {
                ui.dialog = None;
                f.confirmation = Some(confirmation);
                f.problem = match not_asked.why {
                    CodeRefused::Wrong => Some(Problem::WrongCode),
                    CodeRefused::Offline => Some(Problem::Offline),
                    // Not the code: the source says why over the page.
                    CodeRefused::Expired | CodeRefused::NotConfirmed | CodeRefused::StoreRenews => None,
                };
                f.code = rune::TextEdit::new("").secure().revealed(true);
                form::focus(f, Some(form::CODE_KEY));
                None
            }
            // Beebeeb has a deletion scheduled already: its schedule, and the way to undo it.
            None if matches!(source.deletion(), Deletion::Scheduled { .. }) => Some("DW-A82"),
            None => Some("DW-A58"),
        },
    }
}

/// Only the person can stop a plan paid through Apple, and nothing is deleted yet.
const STORE_PLAN_FIRST: &str = "Your account is not deleted yet. Your plan is paid through Apple, and deleting your account doesn't stop it: only you can, in your App Store subscriptions. Until you do, Apple keeps charging you.";
/// The same where the deletion is scheduled already.
const STORE_PLAN: &str = "Your plan is paid through Apple, and deleting your account doesn't stop it: only you can, in your App Store subscriptions. Until you do, Apple keeps charging you.";

/// "Open App Store subscriptions", in the browser: what is open here stays as it is.
fn store_link(t: &Theme) -> El {
    fm::link(1, "Open App Store subscriptions", grid::grid::ROW_DESC, false, t).on_press(|s: &mut State| {
        s.settings
            .ask(crate::frames::settings::Intent::Web("app-store-subscriptions"))
    })
}

/// The notice before the deletion is asked for (`Dialog::StoreRenewal`). Enter is Cancel, never "I know, go on". While
/// the request is out (`out`) nothing closes it: the answer does.
fn store_notice(f: &Form, out: bool, t: &Theme) -> El {
    let mut body = vec![row().key("store-link").w_full().child(store_link(t))];
    if f.problem == Some(Problem::Offline) {
        body.push(said("store-msg", "Beebeeb can't be reached. Nothing was deleted.", t));
    }
    // Keys of their own: the page under the dialog has btn-0 and btn-1.
    let (go_on, _) = button(4, "I know, go on", Look::Danger, out, t);
    let (cancel, _) = button(5, "Cancel", Look::Plain, out, t);
    let close = |s: &mut State| {
        if s.account.pages.delete.waits() {
            return;
        }
        s.account.dialog = None;
        // Cancel after a try that reached nothing: the next press is told again.
        s.account.pages.delete.forget_word();
        form::arrive(&mut s.account);
    };
    let title = "Delete your Beebeeb account?";
    let cancel = if out {
        cancel
    } else {
        cancel.default_button().on_press(close)
    };
    let go_on = go_on.label("I know, go on, destructive");
    let go_on = if out {
        go_on
    } else {
        go_on.on_press(super::act(know_go_on))
    };
    crate::ui::skin::current()
        .dialog_destructive(
            title,
            440.0,
            title,
            Some(STORE_PLAN_FIRST),
            body,
            cancel,
            go_on,
            t,
        )
        .modal(false, close)
}

/// "I know, go on": the only press that gives the word. The same request goes again with it.
fn know_go_on(ui: &mut AccountUi) -> Option<&'static str> {
    if ui.dialog != Some(Dialog::StoreRenewal) || ui.pages.delete.waits() {
        return None;
    }
    ui.pages.delete.known_for = Some(ui.source.as_deref()?.identity().email);
    send_link(ui)
}

/// Step 3 of 4 (DW-A81): nothing is deleted until the link in the email is used.
fn link_sent(source: &dyn AccountSource, f: &Form, email: &str, out: bool, t: &Theme) -> El {
    let mut keys = Keys::new();
    let (opened, _) = button(0, "I've opened the link", Look::Primary, out, t);
    let (cancel, _) = button(1, "Cancel deletion", Look::Plain, out, t);
    let mut body = Vec::new();
    body.extend(offline_notice(source, t));
    body.push(steps(3, 4, "Confirm by email", t));
    // Read first after the heading: a status, not an alert.
    body.push(au::banner(
        &mut keys,
        Tone::Neutral,
        &icons::MAIL,
        Some("Nothing is deleted until you use that link"),
        Some("If you didn't mean to do this, ignore the email: the link expires and nothing happens."),
        false,
        t,
    ));
    if f.problem == Some(Problem::LinkNotUsed) {
        body.push(
            kit::label(
                "link-msg",
                "The link has not been used yet. Nothing is scheduled.",
                grid::grid::ROW_DESC,
                t.text_secondary,
            )
            .role("status")
            .px(grid::grid::GROUP_INSET),
        );
    }
    body.push(send_again(source, false, t));
    let (opened, cancel) = if out {
        (opened, cancel)
    } else {
        (
            opened.on_press(super::act(look_at_the_link)),
            // The password first (D-P40-11): the dialog over this page does the cancel.
            cancel.on_press(|s: &mut State| super::ask(s, Dialog::DeletionPassword(DeletionAsk::Cancel))),
        )
    };
    body.push(grid::buttons_under(
        "buttons-delete",
        opened,
        vec![cancel],
        t,
    ));
    grid::page(
        Header::new("Check your email")
            .description(&format!("We sent a confirmation link to {email}."))
            .back(up("What goes", "DW-A58")),
        body,
        t,
    )
}

/// "I've opened the link": Beebeeb is asked.
fn look_at_the_link(ui: &mut AccountUi) -> Option<&'static str> {
    if ui.pages.delete.waits() {
        return None;
    }
    let got = ui.source.as_deref_mut()?.deletion_call(DeletionCall::LinkUsed);
    started(ui, Step::LinkUsed, got)
}

/// Beebeeb said whether the link was used.
fn link_looked(ui: &mut AccountUi, used: bool) -> Option<&'static str> {
    if used {
        return Some("DW-A82");
    }
    // "Not used" only on Beebeeb's own answer: a check that failed is said by the source (a toast).
    let answered = !ui.source.as_deref()?.notice_failed();
    ui.form.problem = answered.then_some(Problem::LinkNotUsed);
    None
}

/// Step 4 of 4 (DW-A82): scheduled, when, and how to undo it.
fn scheduled(source: &dyn AccountSource, on: &str, store_renews: bool, email: &str, t: &Theme) -> El {
    let mut keys = Keys::new();
    let (undo, _) = button(0, "Undo deletion", Look::Primary, false, t);
    let (sign_out, _) = button(1, "Sign out", Look::Plain, false, t);
    let mut body = Vec::new();
    body.extend(offline_notice(source, t));
    body.push(steps(4, 4, "Scheduled", t));
    if store_renews {
        body.push(grid::notice(
            "notice-store-plan",
            Notice {
                tone: NoticeTone::Grey,
                text: STORE_PLAN.into(),
                action: Some(store_link(t)),
            },
            t,
        ));
    }
    body.push(au::banner(
        &mut keys,
        Tone::Neutral,
        &icons::CLOCK,
        Some("You can undo it until then"),
        // Beebeeb sends no second email at the confirm: the link it sent first undoes it too.
        Some(&format!(
            "The link in the email we sent to {email} undoes it too. You can also undo it here or by signing in. Until then everything works as usual."
        )),
        false,
        t,
    ));
    body.push(
        kit::label(
            "note-0",
            "After that, every product's data is deleted and shredded. Then nothing can bring it back, not you, not Beebeeb.",
            grid::grid::ROW_DESC,
            t.text_tertiary,
        )
        .wrap()
        .w_full()
        .px(grid::grid::GROUP_INSET),
    );
    body.push(grid::buttons_under(
        "buttons-delete",
        // The password first (D-P40-11): the dialog over this page does the undo.
        undo.default_button()
            .on_press(|s: &mut State| super::ask(s, Dialog::DeletionPassword(DeletionAsk::Undo))),
        vec![
            // Signs out of this app; signing in again before that date offers the undo.
            sign_out.on_press(|s: &mut State| {
                super::go(s, "DW-A52");
                super::ask(s, Dialog::SignOutApp);
            }),
        ],
        t,
    ));
    // The date is read in full. It is the last moment it can be undone, as Beebeeb says it; the account is deleted
    // after it.
    grid::page(
        Header::new("Deletion scheduled")
            .description(&format!("Your account will be deleted after {on}."))
            .back(up("Account", "DW-A51")),
        body,
        t,
    )
}

/// Which change of a pending deletion the password is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeletionAsk {
    /// Cancel deletion (DW-A81).
    Cancel,
    /// Undo deletion (DW-A82).
    Undo,
}

/// The password asked over DW-A81 and DW-A82 (`Dialog::DeletionPassword`), and the notice about a store's plan over
/// the steps before the link; else nothing.
pub fn overlay(dialog: Option<&Dialog>, f: &Form, local: &Local, t: &Theme) -> Option<El> {
    match dialog {
        Some(Dialog::DeletionPassword(ask)) => Some(password_ask(*ask, f, local.waits(), t)),
        Some(Dialog::StoreRenewal) => Some(store_notice(f, local.waits(), t)),
        _ => None,
    }
}

/// The ask: the account password, then the change. The board draws no password here (D-P40-11, `FRAMES.md`). On the
/// skin's dialog: a sheet under the title bar on macOS, centred on Windows; Enter presses the action. While its press is
/// out (`out`) nothing closes it: the answer does.
fn password_ask(ask: DeletionAsk, f: &Form, out: bool, t: &Theme) -> El {
    let message = match f.problem {
        Some(Problem::WrongPassword) => Some("Incorrect password. Nothing changed."),
        Some(Problem::Locked) => Some("Unlock first. Nothing changed."),
        Some(Problem::Offline) => Some("Beebeeb can't be reached. Nothing changed."),
        Some(Problem::Unconfirmed) => Some("We couldn't confirm it went through. Look again in a moment."),
        _ => None,
    };
    let (title, action, rest) = match ask {
        DeletionAsk::Cancel => (
            "Cancel the deletion?",
            "Cancel deletion",
            "If the link in the email was used, the deletion is cancelled. If not, nothing is scheduled: ignore the email and the link expires.",
        ),
        DeletionAsk::Undo => (
            "Undo the deletion?",
            "Undo deletion",
            "Your account stays as it is, and nothing is deleted.",
        ),
    };
    let field = fm::bare_field(
        0,
        &Field {
            label: "Account password",
            icon: None,
            message: None,
            error: message.is_some(),
            input_key: form::CURRENT_KEY,
        },
        &f.current,
        typed_into(out, |s: &mut State| &mut s.account.form.current),
        t,
    );
    let mut body = vec![grid::group(
        "group-dlg-delete",
        None,
        vec![grid::row(
            "row-dlg-delete",
            grid::Row::new(&ic::PADLOCK, "Account password", End::FieldNarrow(field))
                .description("To confirm it's you"),
            t,
        )],
        None,
        t,
    )];
    if let Some(message) = message {
        body.push(said("field-0-msg", message, t));
    }
    // Keys of their own: the page under the dialog has btn-0 and btn-1.
    let empty = f.current.text.is_empty() || out;
    let (go, _) = button(4, action, Look::Primary, empty, t);
    let (back, _) = button(5, "Back", Look::Plain, out, t);
    let go = if empty {
        go
    } else {
        go.default_button().on_press(super::act(confirm_ask))
    };
    let close = |s: &mut State| {
        if s.account.pages.delete.waits() {
            return;
        }
        s.account.dialog = None;
        form::arrive(&mut s.account);
    };
    let back = if out { back } else { back.on_press(close) };
    crate::ui::skin::current()
        .dialog(title, 440.0, title, Some(rest), body, back, go, t)
        .modal(false, close)
}

/// The ask's press: a real step-up through the source (as step 1 makes one), then the cancel or the undo with it.
/// A wrong password changes nothing and keeps the dialog open; the typed password goes with the press either way.
fn confirm_ask(ui: &mut AccountUi) -> Option<&'static str> {
    let Some(Dialog::DeletionPassword(ask)) = ui.dialog else {
        return None;
    };
    if ui.pages.delete.waits() {
        return None;
    }
    ui.pages.delete.not_done = None;
    let f = &mut ui.form;
    if f.current.text.is_empty() {
        f.problem = Some(Problem::WrongPassword);
        form::focus(f, Some(form::CURRENT_KEY));
        return None;
    }
    let source = ui.source.as_deref_mut()?;
    let got = source.deletion_call(DeletionCall::Password(Password::from_field(&f.current.text)));
    f.current = form::secure();
    started(ui, Step::Ask(ask), got)
}

/// The password was proven: the cancel or the undo with it.
fn ask_with(ui: &mut AccountUi, ask: DeletionAsk, confirmation: StepUp) -> Option<&'static str> {
    let got = ui.source.as_deref_mut()?.deletion_call(ask_call(ask, confirmation));
    started(ui, Step::Ask(ask), got)
}

/// The call of a cancel or an undo the person confirmed with the password.
fn ask_call(ask: DeletionAsk, confirmation: StepUp) -> DeletionCall<'static> {
    match ask {
        DeletionAsk::Cancel => DeletionCall::Cancel(confirmation),
        DeletionAsk::Undo => DeletionCall::Undo(confirmation),
    }
}

/// How the ask's press ended.
fn ask_ended(ui: &mut AccountUi, ask: DeletionAsk, answer: Result<Deletion, Refused>) -> Option<&'static str> {
    match answer {
        Ok(Deletion::None) => {
            ui.dialog = None;
            // Cancelled: Account says so above its first card until the person leaves it.
            if ask == DeletionAsk::Cancel {
                ui.pages.overview.deletion_cancelled = true;
            }
            Some(match ask {
                DeletionAsk::Cancel => "DW-A51",
                DeletionAsk::Undo => "DW-A83",
            })
        }
        // Nothing was scheduled, so nothing was cancelled: the link still works until it expires, and the page
        // says that nothing is scheduled.
        Ok(Deletion::LinkSent) => {
            ui.dialog = None;
            form::focus(&mut ui.form, None);
            if ui.pane == Pane::DeleteLink {
                ui.form.problem = Some(Problem::LinkNotUsed);
                None
            } else {
                Some("DW-A81")
            }
        }
        // Not undone (the source says why): the schedule stands.
        Ok(Deletion::Scheduled { .. }) => {
            ui.dialog = None;
            form::focus(&mut ui.form, None);
            (ui.pane != Pane::DeleteScheduled).then_some("DW-A82")
        }
        Err(why) => {
            ui.form.problem = Some(refused(why));
            form::focus(&mut ui.form, Some(form::CURRENT_KEY));
            None
        }
    }
}

/// Deletion cancelled (DW-A83): a screen of its own, in the account window's layout.
pub fn undone(name: &str, t: &Theme, cx: &mut Cx<State>) -> El {
    use crate::frames::signin::icons as si;
    let mut keys = Keys::new();
    let column = au::column()
        .child(au::hero_tile(&si::CHECK, Tone::Green, 0.0, t))
        // The result is announced: the heading is the screen's first element.
        .child(au::heading(
            "Deletion cancelled",
            Some("Your account is as it was. Nothing was deleted. We sent an email to say so."),
            true,
            t,
        ))
        .child(
            col()
                .key("au-actions")
                .w_full()
                .gap(crate::theme::scale::space::S6)
                .mt(6.0)
                .child(
                    au::button(
                        &mut keys,
                        "Continue to Drive",
                        None,
                        ButtonKind::Primary,
                        ButtonSize::Lg,
                        ButtonState::Enabled,
                        t,
                    )
                    .default_button()
                    .on_press(|s: &mut State| super::go(s, "DW-0401")),
                ),
        );
    au::page(name, "Drive", [&si::LOCK, &si::PEOPLE, &si::GLOBE], column, t, cx).on_key(super::on_key)
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local {
    /// The account whose person pressed "I know, go on" in this try. It goes along with every request of the try (a
    /// code or a password asked again too), and is gone once the notice is closed or the steps before the link are left
    /// (`AccountUi::show`).
    known_for: Option<String>,
    /// The press that is out, with the number of its call: only that call's answer is taken in. Gone when the page is left
    /// (`AccountUi::show`).
    out: Option<(u64, Step)>,
    /// The cancel or undo whose page was left while its password was being checked: it still goes out. Held until the
    /// cancel or undo itself is answered.
    left: Option<(u64, DeletionAsk)>,
    /// A left cancel or undo that did not go through, said wherever the person is (late::over).
    pub(super) not_done: Option<&'static str>,
}

impl Local {
    /// Whether a press is out: no second one is made.
    pub(super) fn waits(&self) -> bool {
        self.out.is_some()
    }
    /// The session ended: nothing that was left is for the next one.
    pub(super) fn forget_left(&mut self) {
        self.left = None;
        self.not_done = None;
    }
    /// The page was left: no page takes in what is out. A cancel or undo the person confirmed goes on ([`settle`]).
    pub(super) fn leave(&mut self) {
        if let Some((serial, Step::Ask(ask))) = self.out.take() {
            self.left = Some((serial, ask));
        }
    }
    /// Whether the word was given in this try, for the account `email`.
    fn word_of(&self, email: &str) -> bool {
        self.known_for.as_deref() == Some(email)
    }
    pub(super) fn word_given(&self) -> bool {
        self.known_for.is_some()
    }
    pub(super) fn forget_word(&mut self) {
        self.known_for = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::source::{
        AccountSource, BoardAccount, Deletion, DeletionAnswered, Password, Purpose, Refused, BOARD_CODE,
        BOARD_PASSWORD,
    };
    use super::super::tests::{click, key, settle, window};
    use super::super::{form, AccountUi, Dialog, Pane};
    use crate::init;

    fn delete_page(board: BoardAccount) -> rune::Runtime<crate::State> {
        let mut state = init();
        assert!(super::super::scene("DW-A58", &mut state));
        state.account.source = Some(Box::new(board));
        window(state)
    }

    fn password_step(rt: &mut rune::Runtime<crate::State>) {
        rt.update(|s, _| form::type_in(&mut s.account.form.current, BOARD_PASSWORD));
        settle(rt);
        click(rt, "btn-1");
    }

    /// No two-factor: there is no code to ask, so the password step sends the link and the page moves on.
    #[test]
    fn without_two_factor_the_password_goes_straight_to_the_final_step() {
        let mut rt = delete_page(BoardAccount::new().without_two_factor());
        password_step(&mut rt);
        assert_ne!(rt.state.account.pane, Pane::DeleteFactor, "no code step without 2FA");
        assert_eq!(rt.state.account.pane, Pane::DeleteLink);
        assert_eq!(rt.state.account.source.as_ref().unwrap().deletion(), Deletion::LinkSent);
    }

    /// Two-factor on: the code step, as before.
    #[test]
    fn with_two_factor_the_password_asks_the_code() {
        let mut rt = delete_page(BoardAccount::new());
        password_step(&mut rt);
        assert_eq!(rt.state.account.pane, Pane::DeleteFactor);
        assert_eq!(rt.state.account.source.as_ref().unwrap().deletion(), Deletion::None);
    }

    fn type_code(rt: &mut rune::Runtime<crate::State>, code: &'static str) {
        rt.update(move |s, _| form::type_in(&mut s.account.form.code, code));
        settle(rt);
        click(rt, "btn-1");
    }

    fn asked(rt: &rune::Runtime<crate::State>) -> Vec<String> {
        let sent = rt.state.account.source.as_ref().unwrap().sent();
        sent.into_iter()
            .filter(|line| line.starts_with("POST account/deletion"))
            .collect()
    }

    /// A plan a store renews: told first, nothing asked yet, and "I know, go on" needs nothing typed again.
    #[test]
    fn a_store_plan_is_told_before_the_link_and_going_on_sends_it() {
        for two_factor in [true, false] {
            let board = BoardAccount::new().with_store_plan();
            let mut rt = delete_page(if two_factor { board } else { board.without_two_factor() });
            password_step(&mut rt);
            if two_factor {
                type_code(&mut rt, BOARD_CODE);
            }
            assert_eq!(rt.state.account.dialog, Some(Dialog::StoreRenewal));
            assert!(asked(&rt).is_empty());
            click(&mut rt, "link-1-box");
            assert_eq!(
                rt.state.settings.intents,
                vec![crate::frames::settings::Intent::Web("app-store-subscriptions")]
            );
            click(&mut rt, "btn-4");
            assert_eq!(rt.state.account.pane, Pane::DeleteLink);
            assert_eq!(rt.state.account.dialog, None);
            assert_eq!(
                asked(&rt),
                ["POST account/deletion step-up-token code store_renewal_known"]
            );
            assert!(!rt.state.account.pages.delete.word_given(), "for this request only");
        }
    }

    /// Cancel, Escape and Enter give no word: the next press is told again.
    #[test]
    fn leaving_the_store_notice_gives_no_word() {
        for how in ["cancel", "escape", "enter"] {
            let mut rt = delete_page(BoardAccount::new().with_store_plan());
            password_step(&mut rt);
            type_code(&mut rt, BOARD_CODE);
            match how {
                "cancel" => click(&mut rt, "btn-5"),
                "escape" => key(&mut rt, rune::Key::Escape),
                _ => key(&mut rt, rune::Key::Enter),
            }
            assert_eq!(rt.state.account.dialog, None, "{how}");
            type_code(&mut rt, BOARD_CODE);
            assert_eq!(rt.state.account.dialog, Some(Dialog::StoreRenewal), "{how}: told again");
            assert!(asked(&rt).is_empty(), "{how}");
        }
    }

    /// "I know, go on" reached nothing and the notice stayed: Cancel, Escape and Enter take the word back.
    #[test]
    fn leaving_the_store_notice_after_a_try_that_failed_takes_the_word_back() {
        for how in ["cancel", "escape", "enter"] {
            let mut rt = delete_page(BoardAccount::new().with_store_plan());
            password_step(&mut rt);
            type_code(&mut rt, BOARD_CODE);
            // As `know_go_on` leaves it when Beebeeb can't be reached.
            rt.update(|s, _| {
                let email = s.account.source.as_ref().unwrap().identity().email;
                s.account.pages.delete.known_for = Some(email);
                s.account.form.problem = Some(form::Problem::Offline);
            });
            settle(&mut rt);
            match how {
                "cancel" => click(&mut rt, "btn-5"),
                "escape" => key(&mut rt, rune::Key::Escape),
                _ => key(&mut rt, rune::Key::Enter),
            }
            assert_eq!(rt.state.account.dialog, None, "{how}");
            assert!(!rt.state.account.pages.delete.word_given(), "{how}");
            type_code(&mut rt, BOARD_CODE);
            assert_eq!(rt.state.account.dialog, Some(Dialog::StoreRenewal), "{how}: told again");
            assert!(asked(&rt).is_empty(), "{how}");
        }
    }

    /// A code that ran out while the notice was read is asked again, and the word goes along. Closing the window,
    /// leaving the page and another account drop it.
    #[test]
    fn the_word_lasts_for_this_try_only() {
        let after_the_word = || {
            let mut rt = delete_page(BoardAccount::new().with_store_plan());
            password_step(&mut rt);
            type_code(&mut rt, "000000");
            click(&mut rt, "btn-4");
            assert_eq!(rt.state.account.dialog, None);
            assert_eq!(rt.state.account.pane, Pane::DeleteFactor);
            assert_eq!(rt.state.account.form.problem, Some(form::Problem::WrongCode));
            assert!(rt.state.account.pages.delete.word_given());
            rt
        };
        let mut rt = after_the_word();
        type_code(&mut rt, BOARD_CODE);
        assert_eq!(rt.state.account.pane, Pane::DeleteLink, "not told twice");

        let mut rt = after_the_word();
        rt.update(|s, _| super::super::on_window_closed(s));
        assert!(!rt.state.account.pages.delete.word_given());
        assert!(rt.state.account.form.confirmation.is_none());
        assert_eq!(rt.state.account.pane, Pane::Account);

        let mut rt = after_the_word();
        rt.update(|s, _| super::super::go(s, "DW-A51"));
        assert!(!rt.state.account.pages.delete.word_given());

        let mut rt = after_the_word();
        rt.update(|s, _| super::super::end_flows(s));
        assert!(!rt.state.account.pages.delete.word_given());
        assert!(!rt.state.account.pages.delete.word_of("another-account@example.eu"));
    }

    fn scheduled_board() -> BoardAccount {
        BoardAccount::new().with_deletion(Deletion::Scheduled {
            on: "8 November at 19:42".into(),
            store_renews: false,
        })
    }

    /// A cancel confirmed with the password while the page was left still goes out to the source.
    #[test]
    fn a_cancel_confirmed_before_the_page_was_left_is_still_sent() {
        let mut board = scheduled_board();
        let confirmation = board
            .step_up(Password::from_field(BOARD_PASSWORD), Purpose::DeleteAccount)
            .expect("the board's password proves");
        let mut ui = AccountUi {
            source: Some(Box::new(board)),
            ..AccountUi::default()
        };
        ui.pages.delete.out = Some((1, super::Step::Ask(super::DeletionAsk::Cancel)));
        ui.pages.delete.leave();
        super::settle(&mut ui, 1, DeletionAnswered::Password(Ok(confirmation)));
        assert_eq!(ui.source.as_ref().unwrap().deletion(), Deletion::None);
    }

    /// A wrong password after the page was left changes nothing.
    #[test]
    fn a_wrong_password_after_the_page_was_left_changes_nothing() {
        let mut ui = AccountUi {
            source: Some(Box::new(scheduled_board())),
            ..AccountUi::default()
        };
        ui.pages.delete.out = Some((1, super::Step::Ask(super::DeletionAsk::Cancel)));
        ui.pages.delete.leave();
        super::settle(&mut ui, 1, DeletionAnswered::Password(Err(Refused::WrongPassword)));
        assert!(matches!(
            ui.source.as_ref().unwrap().deletion(),
            Deletion::Scheduled { .. }
        ));
    }

    /// The scheduled page says it only while a store renews the plan.
    #[test]
    fn the_scheduled_page_says_that_a_store_renews_the_plan() {
        for (scene, says) in [("A-delete-scheduled", false), ("A-delete-scheduled-store-plan", true)] {
            let mut state = init();
            assert!(super::super::scene(scene, &mut state));
            let rt = window(state);
            let shown = rt
                .elements()
                .into_iter()
                .any(|e| e.text.as_deref() == Some(super::STORE_PLAN));
            assert_eq!(shown, says, "{scene}");
        }
    }
}
