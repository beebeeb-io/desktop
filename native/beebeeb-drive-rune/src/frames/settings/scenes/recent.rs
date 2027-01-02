//! Scenes of Recent notifications (`--scene A-recent`, named after the design frame without size and theme).
//! `A-win-recent` is the same scene rendered with `--skin win`. Fixture data only: the board's alerts.

use super::notifications::{board, open, Sample};
use crate::frames::settings::source::{BoardSettings, ReadState};
use crate::ui::gate::Scene;
use crate::State;

pub const SCENES: &[Scene<State>] = &[
    // RCN-01, RCN-03: the rows, with "New" before the time.
    ("A-recent", |s| open(s, "DW-0791", board())),
    ("A-recent-960", |s| open(s, "DW-0791", board())),
    // Nothing to show.
    ("A-recent-empty", |s| {
        let inner = BoardSettings::new().with_no_recent_alerts();
        open(s, "DW-0791", Sample { inner, ..board() })
    }),
    // RCN-02: the read failed.
    ("A-recent-error", |s| {
        open(
            s,
            "DW-0791",
            Sample {
                recent: ReadState::Failed,
                ..board()
            },
        )
    }),
    ("A-recent-loading", |s| {
        open(
            s,
            "DW-0791",
            Sample {
                recent: ReadState::Loading,
                ..board()
            },
        )
    }),
];
