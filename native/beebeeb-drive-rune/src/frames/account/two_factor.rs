//! Two-factor in settings, on the settings kit of variant A (`design/desktop-settings-2026-12/A-two-factor-*`,
//! `A-backup-codes-*`): its status (DW-A71), setting it up (DW-A69), the backup codes shown once (DW-A70), and the
//! confirm that takes a current code (DW-A72; DW-A78 uses it too).
//!
//! Every row ends with exactly one thing (a value, a button) at -16; every page has its back button. A sub-page goes up
//! one level: the status page to Security, the set-up page to the status page, the codes to "Did you save them?".
//!
//! The set-up key and the backup codes are secrets: `ui::account_form` draws each group as one secure element;
//! copying goes through Rune's secret clipboard, which clears after 60 seconds.

use std::time::Duration;

use crate::theme::icons_settings as ic;
use crate::theme::tokens::{red_text, Theme};
use crate::ui::account_form as fm;
use crate::ui::account_set::{self as set, Look, Size};
use crate::ui::kit;
use crate::ui::settings_grid::{
    self as grid, buttons_under, group, notice, page, row, Back, End, Header, Notice, NoticeTone, Row,
};
use crate::State;
use rune::{el, row as hrow, text, text_input, El, Tx};

use super::form::{self, Form, Problem};
use super::forms::button;
use super::source::{AccountSource, CallKind};
use super::{icons, AccountUi, CodeFor, Dialog, Pane};

/// The clipboard is cleared 60 seconds after a secret was copied (the board's rule).
const CLIPBOARD_CLEARS: Duration = Duration::from_secs(60);

/// What every page of this group says under its title.
const WHY: &str = "A code from your phone at sign-in, so a stolen password is not enough.";
/// Offline, any page (index.md "States").
const OFFLINE_NOTICE: &str = "Can't reach Beebeeb. What's shown here may be out of date.";

pub fn pane(pane: Pane, source: &dyn AccountSource, f: &Form, dialog: Option<&Dialog>, t: &Theme) -> (El, Option<El>) {
    match (pane, &f.setup, &f.codes) {
        (Pane::TwoFactorSetup, Some(_), _) => (setup(f, t), None),
        // The key could not be asked for (no open session) or Beebeeb did not make one: the set-up page says so.
        (Pane::TwoFactorSetup, None, _) if f.problem.is_some() => (setup(f, t), None),
        (Pane::BackupCodes, _, Some(_)) => (
            backup_codes(f, t),
            (dialog == Some(&Dialog::LeaveCodes)).then(|| leave_codes(t)),
        ),
        _ => status(source, f, dialog, t),
    }
}

/// The back button of the status page: up to Security.
const BACK_TO_SECURITY: Back = Back {
    label: "Security",
    go: |s| super::go(s, "DW-A52"),
};

/// An error under a field, in the error's ink (the field's own words).
fn said(key: &str, words: &str, t: &Theme) -> El {
    kit::label(key, words, grid::grid::ROW_DESC, red_text(t.dark))
        .role("alert")
        .wrap()
        .w_full()
        .px(grid::grid::GROUP_INSET)
}

/// The six boxes of a code, 26 × 28 (a row's control height), drawn from ONE text input that lies over them.
fn code_boxes(edit: &rune::TextEdit, t: &Theme) -> El {
    let typed: Vec<char> = edit.text.chars().filter(char::is_ascii_digit).take(6).collect();
    let mut boxes = hrow().key("digits").pixel_snap(false).gap(4.0);
    for i in 0..6 {
        let key = format!("digit-{i}");
        let active = edit.focused && i == typed.len().min(5) && typed.len() < 6;
        let mut b = el()
            .key(key.clone())
            .a11y_hidden()
            .size(26.0, grid::grid::CONTROL_H)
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
                el().key(format!("{key}-text-box"))
                    .child(text(digit).secure().revealed(true).font(CODE_DIGIT).color(t.text)),
            );
        }
        boxes = boxes.child(b);
    }
    let input = text_input(edit, CODE_DIGIT)
        .key(form::CODE_KEY)
        .label("6-digit code")
        .single_line()
        .color(rune::Color::TRANSPARENT)
        .caret(rune::Color::TRANSPARENT, rune::Color::TRANSPARENT)
        .on_edit(|s: &mut State| &mut s.account.form.code)
        // Esc in a field is the page's Esc (cancel, go back): the field does not keep it.
        .on_input_key(|s: &mut State, ev: &rune::KeyEvent, tx: &mut Tx| {
            ev.key == rune::Key::Escape && super::on_key(s, ev, tx)
        })
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    el().key("secure-code")
        .pixel_snap(false)
        .child(el().pixel_snap(false).child(boxes).child(input))
}

/// 15px/600 mono: a digit in its box.
const CODE_DIGIT: rune::TextStyle = rune::TextStyle::new(15.0, 600.0)
    .family(rune::tok::Family::Mono)
    .lh(20.0);

/// The row that takes the six digits of a current code.
fn code_row(key: &str, f: &Form, t: &Theme) -> El {
    row(
        key,
        Row::new(&ic::SHIELD, "6-digit code", End::Code(code_boxes(&f.code, t))),
        t,
    )
}

/// Turn on two-factor (DW-A69): the QR code, the key, the first code.
fn setup(f: &Form, t: &Theme) -> El {
    let header = Header::new("Turn on two-factor authentication")
        .description("Scan the QR code with your authenticator app, then enter the 6-digit code.")
        .back(Back {
            label: "two-factor authentication",
            go: |s| super::go(s, "DW-A71"),
        });
    let Some(setup) = &f.setup else {
        // Not made yet: nothing of a key is drawn. A key still on its way (an earlier request) is waited for; when
        // Beebeeb did not make one, the page says so.
        let words = if f.problem == Some(Problem::StillOut) {
            super::forms::STILL_OUT
        } else {
            "Could not start the set-up. Check your connection, go back and try again."
        };
        return page(
            header,
            vec![notice(
                "notice-two-factor-setup",
                Notice {
                    tone: NoticeTone::Error,
                    text: words.into(),
                    action: None,
                },
                t,
            )],
            t,
        );
    };
    let complete = form::code(f, 6).len() == 6;
    let copy = set::button("btn-copy", "Copy key", None, Look::Plain, Size::Medium, false, t).on_press_tx(
        |s: &mut State, tx: &mut Tx| {
            let f = &mut s.account.form;
            if let Some(setup) = &f.setup {
                f.copied = Some(tx.copy_secret(setup.key.expose(), CLIPBOARD_CLEARS));
            }
        },
    );
    // The QR code and the key at the left; Copy key ends the row at -16, centred.
    let key_row = el()
        .key("row-two-factor-key")
        .w_full()
        .px(grid::grid::ROW_PAD)
        .py(10.0)
        .child(fm::setup(
            &setup.modules,
            setup.key.expose(),
            el().key("copy-slot").size(0.0, 0.0),
            t,
        ))
        .child(
            el().key("row-two-factor-key-copy")
                .pin(None, Some(0.0), Some(grid::grid::ROW_PAD), Some(0.0))
                .center_y()
                .child(copy),
        );
    let (cancel, _) = button(0, "Cancel", Look::Plain, false, t);
    let (turn_on_el, _) = button(1, "Turn on", Look::Primary, !complete, t);
    let turn_on_el = if complete {
        turn_on_el.default_button().on_press(super::act(turn_on))
    } else {
        turn_on_el
    };
    let mut body = Vec::new();
    if f.problem.is_some() {
        let words = if f.key_replaced {
            "That code was wrong, so the key changed. Scan the new code and try again."
        } else if f.problem == Some(Problem::Offline) {
            "Beebeeb could not be reached. Nothing was changed."
        } else if f.problem == Some(Problem::StillOut) {
            super::forms::STILL_OUT
        } else {
            "Invalid code. Try again."
        };
        body.push(notice(
            "notice-two-factor-setup",
            Notice {
                tone: NoticeTone::Error,
                text: words.into(),
                action: None,
            },
            t,
        ));
    }
    body.push(group("group-two-factor-key", None, vec![key_row], None, t));
    if f.copied.is_some() {
        body.push(
            kit::label(
                "copied",
                "Copied. It leaves the clipboard after 60 seconds.",
                grid::grid::ROW_DESC,
                t.text_tertiary,
            )
            .role("status")
            .wrap()
            .w_full()
            .mt(-16.0)
            .px(grid::grid::GROUP_INSET),
        );
    }
    body.push(group(
        "group-two-factor-code",
        None,
        vec![code_row("row-two-factor-code", f, t)],
        None,
        t,
    ));
    body.push(buttons_under(
        "buttons-two-factor-setup",
        turn_on_el,
        vec![cancel.on_press(|s: &mut State| super::go(s, "DW-A52"))],
        t,
    ));
    page(header, body, t)
}

/// Checks the first code; on success two-factor is on and the backup codes are shown once.
pub(super) fn turn_on(ui: &mut AccountUi) -> Option<&'static str> {
    let code = form::code(&ui.form, 6);
    if ui.form.waiting.is_none()
        && super::calls::start(ui, CallKind::TurnOnTwoFactor, &code, "") == super::calls::Start::NotStarted
    {
        // No open session: nothing was sent.
        ui.form.problem = Some(Problem::Offline);
    }
    None
}

/// The codes as they are copied and saved: numbered, under a heading.
fn codes_text(f: &Form) -> String {
    let mut text = String::from("Beebeeb backup codes\n");
    for (i, code) in f.codes.iter().flatten().enumerate() {
        text.push_str(&format!("{}. {}\n", i + 1, code.expose()));
    }
    text
}

/// Save your backup codes (DW-A70): shown on this page only.
fn backup_codes(f: &Form, t: &Theme) -> El {
    let shown: Vec<&str> = f.codes.iter().flatten().map(|c| c.expose()).collect();
    let copy = set::button("btn-0", "Copy all codes", None, Look::Plain, Size::Medium, false, t).on_press_tx(
        |s: &mut State, tx: &mut Tx| {
            let f = &mut s.account.form;
            let text = codes_text(f);
            f.copied = Some(tx.copy_secret(text, CLIPBOARD_CLEARS));
        },
    );
    let save = set::button("btn-1", "Save as text…", None, Look::Plain, Size::Medium, false, t).on_press_tx(
        |s: &mut State, tx: &mut Tx| {
            let _ = (&s, &tx);
            // A Mac's sandbox is opened by the app's own save panel (Rune's file dialogs are not built in).
            #[cfg(target_os = "macos")]
            {
                let text = zeroize::Zeroizing::new(codes_text(&s.account.form));
                let platform = s.shell.platform();
                match crate::shell::secret_save::save_text(&*platform, "beebeeb-backup-codes.txt", text) {
                    Ok(Some(path)) => s.account.form.saved = Some(Ok(path.display().to_string())),
                    Ok(None) => {}
                    Err(why) => s.account.form.saved = Some(Err(why)),
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let options = rune::FileDialogOptions {
                    title: "Save your backup codes".into(),
                    file_name: Some("beebeeb-backup-codes.txt".into()),
                    ..Default::default()
                }
                .filter("Text", &["txt"]);
                tx.save_file(options, |s: &mut State, answer, _: &mut Tx| {
                    let f = &mut s.account.form;
                    if let Ok(Some(path)) = answer {
                        let text = zeroize::Zeroizing::new(codes_text(f));
                        f.saved = Some(match crate::shell::secret_save::write_private(&path, text.as_bytes()) {
                            Ok(()) => Ok(path.display().to_string()),
                            Err(()) => Err(crate::shell::secret_save::NOT_SAVED.to_string()),
                        });
                    }
                });
            }
        },
    );
    let (done, _) = button(2, "I've saved them", Look::Primary, false, t);
    let mut body = vec![
        fm::codes(&shown, t),
        // 8 under the card, in line with the icons of the other pages.
        kit::label(
            "note-0",
            concat!(
                "Keep them apart from ",
                beebeeb_engine::device_word!(),
                ": in a password manager or printed."
            ),
            grid::grid::ROW_DESC,
            t.text_tertiary,
        )
        .w_full()
        .mt(-16.0)
        .px(grid::grid::GROUP_INSET),
    ];
    if let Some(saved) = &f.saved {
        let (words, ink) = match saved {
            Ok(path) => (format!("Saved to {path}."), t.text_tertiary),
            Err(why) => (format!("Not saved: {why}"), red_text(t.dark)),
        };
        body.push(
            kit::label("saved", words, grid::grid::ROW_DESC, ink)
                .role("status")
                .wrap()
                .w_full()
                .mt(-16.0)
                .px(grid::grid::GROUP_INSET),
        );
    }
    if f.copied.is_some() {
        body.push(
            kit::label(
                "copied",
                "Copied. It leaves the clipboard after 60 seconds.",
                grid::grid::ROW_DESC,
                t.text_tertiary,
            )
            .role("status")
            .wrap()
            .w_full()
            .mt(-16.0)
            .px(grid::grid::GROUP_INSET),
        );
    }
    // Copy and Save at the left, the main button at -16 of the column.
    body.push(
        hrow()
            .key("codes-actions")
            .w_full()
            .mt(-12.0)
            .gap(8.0)
            .center_y()
            .child(copy)
            .child(save)
            .child(el().grow(1.0))
            .child(done.default_button().on_press(|s: &mut State| super::go(s, "DW-A71"))),
    );
    page(
        Header::new("Save your backup codes")
            .description("They won't be shown again. Each one works once if you lose your authenticator.")
            .back(Back {
                label: "two-factor authentication",
                go: |s| super::ask(s, Dialog::LeaveCodes),
            }),
        body,
        t,
    )
}

/// Leaving the codes without "I've saved them": the board's own question.
fn leave_codes(t: &Theme) -> El {
    let (leave, _) = button(3, "I've saved them", Look::Primary, false, t);
    let (stay, _) = button(4, "Go back", Look::Plain, false, t);
    crate::ui::skin::current()
        .dialog(
            "Did you save your backup codes?",
            440.0,
            "Did you save your backup codes?",
            Some("They won't be shown again."),
            Vec::new(),
            stay.on_press(|s: &mut State| s.account.dialog = None),
            leave.default_button().on_press(|s: &mut State| super::go(s, "DW-A71")),
            t,
        )
        .modal(false, |s: &mut State| s.account.dialog = None)
}

/// Two-factor authentication (DW-A71): on since when, the codes left, the ways to change it.
fn status(source: &dyn AccountSource, f: &Form, dialog: Option<&Dialog>, t: &Theme) -> (El, Option<El>) {
    let two = source.two_factor();
    let confirm = match dialog {
        Some(Dialog::Code(code_for)) => Some(code_dialog(*code_for, f, t)),
        _ => None,
    };
    let header = Header::new("Two-factor authentication")
        .description(WHY)
        .back(BACK_TO_SECURITY);
    let mut body = Vec::new();
    if source.offline() {
        body.push(notice(
            "notice-two-factor-offline",
            Notice {
                tone: NoticeTone::Grey,
                text: OFFLINE_NOTICE.into(),
                action: None,
            },
            t,
        ));
    }
    if !two.on {
        // Off: the one thing to do here is to turn it on (the set-up page, DW-A69): the page's one amber button.
        let turn_on = set::button("btn-0", "Turn on", None, Look::Primary, Size::Medium, false, t)
            .on_press(|s: &mut State| super::go(s, "DW-A69"));
        body.push(group(
            "group-two-factor-status",
            None,
            vec![row(
                "row-two-factor-status",
                Row::new(&ic::SHIELD, "Two-factor authentication", End::Code(turn_on))
                    .description("Off. A new sign-in needs only your password"),
                t,
            )],
            Some("A second factor keeps out someone who has your password."),
            t,
        ));
        return (page(header, body, t), None);
    }
    // A fact the source does not know (empty, or no codes counted) is not drawn: never an invented date or a 0.
    let value = |slug: &str, icon: &'static rune::Icon, title: &str, v: &str| {
        row(
            &format!("row-two-factor-{slug}"),
            Row::new(icon, title, End::Value(v.into())),
            t,
        )
    };
    let mut facts = vec![value("status", &ic::SHIELD, "Two-factor authentication", "On")];
    if !two.added.is_empty() {
        facts.push(value("added", &ic::CLOCK, "Added", &two.added));
    }
    if !two.last_used.is_empty() {
        facts.push(value("last-used", &ic::ACTIVITY, "Last used", &two.last_used));
    }
    body.push(group("group-two-factor-status", None, facts, None, t));
    // At 2 codes or fewer the row is red and says what to do.
    let counted = two.codes_total > 0;
    let low = counted && two.codes_left <= 2;
    let asks = |slug: &str, r: Row, code_for: CodeFor| {
        row(&format!("row-two-factor-{slug}"), r, t)
            .on_press(move |s: &mut State| super::ask(s, Dialog::Code(code_for)))
    };
    let mut codes = Vec::new();
    if counted {
        let mut left = Row::new(
            &ic::KEY,
            "Codes left",
            End::Value(format!("{} of {}", two.codes_left, two.codes_total)),
        );
        if low {
            left = left.description("Make new codes before you run out").danger();
        }
        codes.push(row("row-two-factor-codes-left", left, t));
    }
    codes.push(asks(
        "new-codes",
        Row::new(
            &icons::REFRESH,
            "Make new backup codes",
            End::Button {
                label: "Make new".into(),
                asks: true,
            },
        )
        .description("The old codes stop working"),
        CodeFor::NewBackupCodes,
    ));
    body.push(group(
        "group-two-factor-codes",
        Some("Backup codes"),
        codes,
        Some("Each backup code works once."),
        t,
    ));
    body.push(group(
        "group-two-factor-change",
        Some("Change or turn off"),
        vec![
            asks(
                "move",
                Row::new(
                    &ic::DEVICE_PHONE,
                    "Move to a new authenticator",
                    End::Button {
                        label: "Move".into(),
                        asks: true,
                    },
                )
                .description("You scan a new QR code"),
                CodeFor::MoveAuthenticator,
            ),
            asks(
                "turn-off",
                Row::new(
                    &ic::SHIELD,
                    "Turn off two-factor authentication",
                    End::Button {
                        label: "Turn off".into(),
                        asks: true,
                    },
                )
                .description("A new sign-in then needs only your password")
                .danger(),
                CodeFor::TurnOffTwoFactor,
            ),
        ],
        Some("Lost your authenticator? Sign in with a backup code, another signed-in device or your master key."),
        t,
    ));
    (page(header, body, t), confirm)
}

/// The confirm that takes a current code (DW-A72, DW-A78, and the two the board names without
/// drawing them: new backup codes, a new authenticator). Its action is the default button once
/// six digits are typed; Esc cancels.
pub(super) fn code_dialog(code_for: CodeFor, f: &Form, t: &Theme) -> El {
    let complete = form::code(f, 6).len() == 6;
    let destructive = matches!(code_for, CodeFor::TurnOffTwoFactor | CodeFor::StopActivity);
    let action = form::code_action(code_for);
    let (act_el, _) = button(
        0,
        action,
        if destructive { Look::Danger } else { Look::Primary },
        !complete,
        t,
    );
    let mut act_el = act_el.on_press(super::act(confirm_code));
    if destructive {
        act_el = act_el.label(format!("{action}, destructive"));
    }
    if complete {
        act_el = act_el.default_button();
    }
    let (cancel, _) = button(1, "Cancel", Look::Plain, false, t);
    let cancel = cancel.on_press(|s: &mut State| {
        s.account.dialog = None;
        form::arrive(&mut s.account);
    });
    let (title, sub, lead) = match code_for {
        CodeFor::TurnOffTwoFactor => (
            "Turn off two-factor authentication?",
            Some(
                "A new sign-in will then need only your password, which is less safe. Your backup codes stop working too. Enter a code from your authenticator to confirm.",
            ),
            None,
        ),
        CodeFor::NewBackupCodes => (
            "Make new backup codes?",
            Some("The old codes stop working. Enter a code from your authenticator to confirm."),
            None,
        ),
        CodeFor::MoveAuthenticator => (
            "Move to a new authenticator?",
            Some(
                "Enter a code from your current authenticator. Then you scan a new QR code, and the old authenticator and backup codes stop working.",
            ),
            None,
        ),
        CodeFor::StopActivity => (
            "Turn off security logging?",
            None,
            Some(fm::lead_paragraph(
                "You may not notice if someone else gets into your account.",
                "Nothing new is recorded, and what was recorded is deleted within 30 days. This can't be undone.",
                t,
            )),
        ),
    };
    let mut body: Vec<El> = lead.into_iter().collect();
    body.push(group(
        "group-dlg-two-factor-code",
        None,
        vec![code_row("row-dlg-two-factor-code", f, t)],
        None,
        t,
    ));
    if let Some(problem) = f.problem {
        body.push(said(
            "code-msg",
            match problem {
                Problem::Offline => "Beebeeb could not be reached. Nothing was changed.",
                Problem::StillOut => super::forms::STILL_OUT,
                _ => "Incorrect code. Try again.",
            },
            t,
        ));
    }
    crate::ui::skin::current()
        .dialog(title, 440.0, title, sub, body, cancel, act_el, t)
        .modal(false, |s: &mut State| {
            s.account.dialog = None;
            form::arrive(&mut s.account);
        })
}

/// The press of a code confirm's action (the scenes press it too).
pub(super) fn press_confirm(ui: &mut AccountUi) -> Option<&'static str> {
    confirm_code(ui)
}

/// The press of a code confirm's action: nothing changes unless the server takes the code.
fn confirm_code(ui: &mut AccountUi) -> Option<&'static str> {
    let Some(Dialog::Code(code_for)) = ui.dialog.clone() else {
        return None;
    };
    let code = form::code(&ui.form, 6);
    if ui.form.waiting.is_some() {
        return None;
    }
    // Stopping the recording asks the password, never a code (`activity::stop_with_password`): no call here.
    let kind = match code_for {
        CodeFor::TurnOffTwoFactor => CallKind::TurnOffTwoFactor,
        CodeFor::MoveAuthenticator => CallKind::CheckCode,
        CodeFor::NewBackupCodes => CallKind::NewBackupCodes,
        CodeFor::StopActivity => return None,
    };
    if code.len() < 6 {
        // Not a whole code: refused here, nothing is sent.
        ui.form.problem = Some(Problem::WrongCode);
        form::focus(&mut ui.form, Some(form::CODE_KEY));
        return None;
    }
    if super::calls::start(ui, kind, &code, "") == super::calls::Start::NotStarted {
        // No open session: nothing was sent.
        ui.form.problem = Some(Problem::Offline);
    }
    None
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
