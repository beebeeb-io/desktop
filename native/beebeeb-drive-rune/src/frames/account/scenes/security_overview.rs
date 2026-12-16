//! Scenes of the Security page (`--scene A-security`, named after the design frame without size and theme).
//! `A-win-security` is the same scene rendered with `--skin win`. Filled further by its page task.

use crate::State;
use crate::ui::gate::Scene;

pub const SCENES: &[Scene<State>] = &[
    // The shell and the sidebar of variant A; the page body is still the old Security page until set-02.
    ("A-security", |s| super::super::open_on(s, "DW-A52")),
];
