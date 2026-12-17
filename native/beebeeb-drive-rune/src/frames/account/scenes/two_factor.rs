//! Scenes of the Two-factor pages (`--scene A-two-factor`, named after the design frame without size and theme).
//! `A-win-two-factor` is the same scene rendered with `--skin win`; the 960 and dark frames are the same scene at
//! another size and theme (the `-960` names are kept so a render leg can ask for them by the frame's own name).
//! Fixture data only: the board's account (6 of 8 codes left, added "28 Oct").

use crate::frames::account::source::{BoardAccount, BOARD_CODE};
use crate::frames::account::{form, go, take_answers, two_factor, CodeFor, Dialog};
use crate::ui::gate::Scene;
use crate::State;

fn open(s: &mut State, frame: &'static str) {
    s.account.source = Some(Box::new(BoardAccount::new()));
    go(s, frame);
}

/// A confirm over the status page, two digits typed ("51").
fn confirm(s: &mut State, code_for: CodeFor) {
    open(s, "DW-A71");
    super::super::ask(s, Dialog::Code(code_for));
    form::type_in(&mut s.account.form.code, "51");
}

/// Two-factor turned off: the status page after a confirmed "Turn off".
fn off(s: &mut State) {
    open(s, "DW-A71");
    super::super::ask(s, Dialog::Code(CodeFor::TurnOffTwoFactor));
    form::type_in(&mut s.account.form.code, BOARD_CODE);
    two_factor::press_confirm(&mut s.account);
    take_answers(s);
    // The answer sends the person up to Security; the frame is the status page.
    go(s, "DW-A71");
}

/// The set-up page, its key made, two digits typed.
fn setup(s: &mut State) {
    open(s, "DW-A69");
    take_answers(s);
    form::type_in(&mut s.account.form.code, "51");
}

/// The backup codes, shown once, after a confirmed first code.
fn codes(s: &mut State) {
    open(s, "DW-A69");
    take_answers(s);
    form::type_in(&mut s.account.form.code, BOARD_CODE);
    if let Some(frame) = two_factor::turn_on(&mut s.account) {
        go(s, frame);
    }
    take_answers(s);
}

fn leave(s: &mut State) {
    codes(s);
    super::super::ask(s, Dialog::LeaveCodes);
}

pub const SCENES: &[Scene<State>] = &[
    ("A-two-factor", |s| open(s, "DW-A71")),
    ("A-two-factor-960", |s| open(s, "DW-A71")),
    ("A-two-factor-off", off),
    ("A-two-factor-off-960", off),
    ("A-two-factor-setup", setup),
    ("A-two-factor-setup-960", setup),
    ("A-two-factor-move", |s| confirm(s, CodeFor::MoveAuthenticator)),
    ("A-two-factor-turn-off", |s| confirm(s, CodeFor::TurnOffTwoFactor)),
    ("A-two-factor-new-codes", |s| confirm(s, CodeFor::NewBackupCodes)),
    ("A-backup-codes", codes),
    ("A-backup-codes-960", codes),
    ("A-backup-codes-leave", leave),
];
