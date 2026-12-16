//! Scenes of the Keep on this Mac dialog (`--scene A-keep`, named after the design frame without size and theme).
//! `A-win-keep` is the same scene rendered with `--skin win`; `A-keep-960` the same at 960 x 640.

use crate::State;
use crate::ui::gate::Scene;

use super::super::{drive, keep, open_on};

/// The dialog on the board's folders, Lisbon trip open, Documents unchecked, Day 1 checked.
fn tree(s: &mut State) {
    open_on(s, "DW-0784");
    let draft = &mut s.settings.more.keep;
    draft.toggle_open("lisbon");
    draft.toggle("documents");
    draft.toggle("lisbon/day-1");
}

pub const SCENES: &[Scene<State>] = &[
    ("A-keep", tree),
    ("A-keep-960", tree),
    ("A-keep-loading", |s| {
        s.settings.drive = Box::new(drive::BoardDrive::new().with_keep(keep::Keep::Loading));
        open_on(s, "DW-0784");
    }),
    ("A-keep-empty", |s| {
        s.settings.drive = Box::new(drive::BoardDrive::new().with_keep(keep::Keep::Ready {
            folders: Vec::new(),
            total_mb: 0.0,
        }));
        open_on(s, "DW-0784");
    }),
    ("A-keep-error", |s| {
        s.settings.drive = Box::new(drive::BoardDrive::new().with_keep(keep::Keep::Failed));
        open_on(s, "DW-0784");
    }),
    // Documents unchecked, Day 1 checked: "Stop keeping Documents on this Mac?"
    ("A-keep-stop", |s| {
        open_on(s, "DW-0784");
        let draft = &mut s.settings.more.keep;
        draft.toggle("documents");
        draft.toggle("lisbon/day-1");
        super::super::go(s, "DW-0784b");
    }),
];
