//! Scenes of the General page (`--scene A-general`, named after the design frame without size and theme).
//! `A-win-general` is the same scene rendered with `--skin win`. Filled further by its page task.

use crate::State;
use crate::ui::gate::Scene;

pub const SCENES: &[Scene<State>] = &[
    // The shell and the sidebar of variant A; the page body is still the old General page until set-11. The account
    // head shows the board's person.
    ("A-general", |s| {
        s.account.source = Some(Box::new(crate::frames::account::source::BoardAccount::new()));
        super::super::open_on(s, "DW-0701");
    }),
];
