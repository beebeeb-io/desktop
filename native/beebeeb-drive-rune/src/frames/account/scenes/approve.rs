//! Scenes of the `approve` page (`--scene A-<page>`, named after the design frame without size and theme; the -960
//! frames are the same scenes at `--size 960x640`).

use crate::ui::gate::Scene;
use crate::State;

use super::super::approve::scene_named;

pub const SCENES: &[Scene<State>] = &[
    ("A-approve", |s| scene_named(s, "A-approve")),
    ("A-approve-error", |s| scene_named(s, "A-approve-error")),
    ("A-approve-review", |s| scene_named(s, "A-approve-review")),
    ("A-approve-unusual", |s| scene_named(s, "A-approve-unusual")),
    ("A-approve-done", |s| scene_named(s, "A-approve-done")),
    ("A-approve-denied", |s| scene_named(s, "A-approve-denied")),
    ("A-approve-expired", |s| scene_named(s, "A-approve-expired")),
    ("A-approve-handled", |s| scene_named(s, "A-approve-handled")),
    ("A-approve-not-denied", |s| scene_named(s, "A-approve-not-denied")),
    ("A-approve-unknown", |s| scene_named(s, "A-approve-unknown")),
    ("A-approve-too-late", |s| scene_named(s, "A-approve-too-late")),
];
