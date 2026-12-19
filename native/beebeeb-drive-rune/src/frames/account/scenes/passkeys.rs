//! Scenes of the `passkeys` page (`--scene A-<page>`, named after the design frame without size and theme).
//! `A-win-passkeys` and `A-win-passkeys-empty` are the same scenes rendered with `--skin win` (the Add button
//! then shows; on the Mac there is the note instead); the 960 and dark frames are the same scene at another size and
//! theme. `A-win-passkeys-add` is the Windows dialog.

use crate::frames::account::passkeys;
use crate::frames::account::source::BoardAccount;
use crate::ui::gate::Scene;
use crate::State;

fn list(s: &mut State) {
    passkeys::render_password(false);
    s.account.source = Some(Box::new(BoardAccount::new()));
    super::super::go(s, "DW-A73");
}

pub const SCENES: &[Scene<State>] = &[
    ("A-passkeys", list),
    ("A-passkeys-empty", |s| {
        passkeys::render_password(false);
        s.account.source = Some(Box::new(BoardAccount::new().without_passkeys()));
        super::super::go(s, "DW-A74");
    }),
    ("A-passkeys-menu", |s| {
        list(s);
        super::super::ask(s, super::super::Dialog::PasskeyMenu("pk-icloud".into()));
    }),
    ("A-passkeys-rename", |s| {
        list(s);
        passkeys::start_rename(s, "pk-icloud".into());
    }),
    ("A-passkeys-remove", |s| {
        list(s);
        passkeys::render_password(true);
        super::super::ask(s, super::super::Dialog::RemovePasskey("pk-icloud".into()));
        super::super::form::focus(&mut s.account.form, Some(super::super::form::CURRENT_KEY));
    }),
    ("A-win-passkeys-add", |s| {
        list(s);
        passkeys::render_password(true);
        passkeys::open_add(s);
    }),
];
