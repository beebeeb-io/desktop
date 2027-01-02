//! Scenes of the Account page (`--scene A-account`, named after the design frame without size and theme). The -960 and
//! -full frames and `A-win-account` are the same scene at another size or with `--skin win`. Fixture data only: the board's
//! account (Anna Visser, a 1 TB plan with 240 GB used, VPN signed in on this computer).

use crate::frames::account::overview;
use crate::frames::account::sign_out::SigningOut;
use crate::frames::account::source::{BoardAccount, PaneState};
use crate::ui::gate::Scene;
use crate::State;

/// Account open on the board's account. `offline`, `state` and `cancelled` are what the page is drawn as instead of what
/// the (always ready, always reachable) fixture says.
fn open(s: &mut State, offline: bool, state: Option<PaneState>, cancelled: bool) {
    overview::render_as(offline, state, cancelled);
    s.account.source = Some(Box::new(BoardAccount::new()));
    crate::frames::account::go(s, "DW-A51");
}

fn plain(s: &mut State) {
    open(s, false, None, false);
}

/// A-account-signout and friends: the confirm over the page.
fn confirm(s: &mut State, frame: &'static str) {
    open(s, false, None, false);
    crate::frames::account::go(s, frame);
}

pub const SCENES: &[Scene<State>] = &[
    ("A-account", plain),
    ("A-account-960", plain),
    ("A-account-full", plain),
    ("A-account-loading", |s| open(s, false, Some(PaneState::Loading), false)),
    ("A-account-error", |s| open(s, false, Some(PaneState::Failed), false)),
    ("A-account-ended", |s| {
        open(s, false, Some(PaneState::SessionEnded), false)
    }),
    ("A-account-offline", |s| open(s, true, None, false)),
    ("A-account-deletion-cancelled", |s| open(s, false, None, true)),
    ("A-account-signout", |s| confirm(s, "DW-A57")),
    ("A-account-signout-busy", |s| {
        confirm(s, "DW-A57");
        s.account.signing_out.waiting = Some(false);
    }),
    ("A-account-signout-unsaved", |s| {
        confirm(s, "DW-A57");
        s.account.unsaved_name = "Budget 2026.xlsx".into();
        s.account.signing_out = SigningOut {
            unsaved: true,
            ..SigningOut::default()
        };
    }),
    ("A-account-signout-all", |s| confirm(s, "DW-A57a")),
];
