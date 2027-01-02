//! Scenes of the sessions page (`--scene A-<page>`, named after the design frame without size and theme). The 960 and
//! dark frames are the same scene at another size and theme; `A-win-devices` is `A-devices` with `--skin win`.

use super::super::sessions::{render_as, render_toast, RenderAs};
use crate::frames::account::source::{AccountSource, BoardAccount};
use crate::ui::gate::Scene;
use crate::State;

/// The board's account on the page; `only` keeps this device and nothing else signed in.
fn open(s: &mut State, only: bool, what: RenderAs, toast: bool) {
    render_as(what);
    render_toast(toast);
    let mut source = BoardAccount::new();
    if only {
        source.sign_out_everywhere_else();
    }
    s.account.source = Some(Box::new(source));
    super::super::go(s, "DW-A55");
}

pub const SCENES: &[Scene<State>] = &[
    ("A-devices", |s| open(s, false, RenderAs::List, false)),
    ("A-devices-960", |s| open(s, false, RenderAs::List, false)),
    ("A-devices-only", |s| open(s, true, RenderAs::List, false)),
    ("A-devices-loading", |s| open(s, false, RenderAs::Loading, false)),
    ("A-devices-error", |s| open(s, false, RenderAs::Failed, false)),
    ("A-devices-signout", |s| {
        open(s, false, RenderAs::List, false);
        super::super::confirm_device(s, "dev-iphone".into());
    }),
    ("A-devices-signout-all", |s| {
        open(s, false, RenderAs::List, false);
        s.account.dialog = Some(super::super::Dialog::SignOutElsewhere);
    }),
    ("A-devices-toast", |s| open(s, false, RenderAs::List, true)),
];
