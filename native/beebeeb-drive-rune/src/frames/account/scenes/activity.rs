//! Scenes of the `activity` page (`--scene A-activity`, named after the design frame without size and theme).
//! `A-win-activity` is the same scene with `--skin win`; `A-activity-960` is it at 960 x 640, the same scene.

use crate::frames::account::activity::{render_as, Shown};
use crate::frames::account::source::BoardAccount;
use crate::ui::gate::Scene;
use crate::State;

fn open(s: &mut State, shown: Shown, off: bool) {
    render_as(shown);
    let board = if off {
        BoardAccount::new().without_activity()
    } else {
        BoardAccount::new()
    };
    s.account.source = Some(Box::new(board));
    super::super::go(s, "DW-A77");
}

pub const SCENES: &[Scene<State>] = &[
    ("A-activity", |s| open(s, Shown::Log, false)),
    ("A-activity-960", |s| open(s, Shown::Log, false)),
    ("A-activity-turn-off", |s| {
        open(s, Shown::Log, false);
        super::super::go(s, "DW-A78");
    }),
    ("A-activity-off", |s| open(s, Shown::Log, true)),
    ("A-activity-loading", |s| open(s, Shown::Loading, false)),
    ("A-activity-error", |s| open(s, Shown::Failed, false)),
];
