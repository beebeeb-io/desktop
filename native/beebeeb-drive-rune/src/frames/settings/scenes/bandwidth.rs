//! Scenes of the Bandwidth page (`--scene A-<page>`, named after the design frame without size and theme). `A-bandwidth-960` is the same scene at
//! 960 x 640, `A-win-bandwidth` the same scene rendered with `--skin win` (that is where Sync on metered connections shows).

use super::super::bandwidth::Held;
use super::super::bandwidth_data::Direction;
use super::super::drive::BoardDrive;
use super::super::MenuKind;
use crate::ui::gate::Scene;
use crate::State;

/// The page on `drive`, as the sidebar's person (the board's Anna) sees it.
fn open(s: &mut State, drive: BoardDrive) {
    s.account.source = Some(Box::new(crate::frames::account::source::BoardAccount::new()));
    s.settings.drive = Box::new(drive);
    super::super::open_on(s, "DW-0785");
    s.settings.bandwidth = Held::default();
}

pub const SCENES: &[Scene<State>] = &[
    ("A-bandwidth", |s| open(s, BoardDrive::new())),
    ("A-bandwidth-idle", |s| open(s, BoardDrive::new().with_bandwidth_idle())),
    ("A-bandwidth-empty", |s| {
        open(s, BoardDrive::new().with_no_traffic_recorded())
    }),
    ("A-bandwidth-limit-menu", |s| {
        open(s, BoardDrive::new());
        let kind = MenuKind::SpeedLimit(Direction::Upload);
        s.settings.toggle_menu(kind);
    }),
    ("A-bandwidth-limited", |s| {
        open(s, BoardDrive::new());
        s.settings.choose(MenuKind::SpeedLimit(Direction::Upload), 1);
    }),
];
