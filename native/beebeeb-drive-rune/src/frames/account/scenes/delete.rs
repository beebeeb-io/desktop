//! Scenes of the `delete` page (`--scene A-<page>`, named after the design frame without size and theme).
//! `A-win-delete*` is the same scene rendered with `--skin win`; the 960 and dark frames are the same scene at another
//! size and theme. Fixture data only: the board's account, its password and the date the design frames draw.

use crate::frames::account::delete::DeletionAsk;
use crate::frames::account::source::{BoardAccount, Deletion, BOARD_PASSWORD};
use crate::frames::account::{form, Dialog};
use crate::ui::gate::Scene;
use crate::State;

/// The date the design frames draw.
const ON: &str = "5 January at 18:42";

fn scheduled(s: &mut State) {
    s.account.source = Some(Box::new(
        BoardAccount::new().with_deletion(Deletion::Scheduled { on: ON.into() }),
    ));
    super::super::go(s, "DW-A82");
}

fn link_sent(s: &mut State) {
    s.account.source = Some(Box::new(BoardAccount::new().with_deletion(Deletion::LinkSent)));
    super::super::go(s, "DW-A81");
}

pub const SCENES: &[Scene<State>] = &[
    // Step 1: nothing typed, the password field holds the focus.
    ("A-delete", |s| super::super::go(s, "DW-A58")),
    // Step 2: the first two digits typed.
    ("A-delete-code", |s| {
        super::super::go(s, "DW-A58");
        form::type_in(&mut s.account.form.current, BOARD_PASSWORD);
        if let Some(frame) = super::super::delete::check_password(&mut s.account) {
            super::super::go(s, frame);
        }
        form::type_in(&mut s.account.form.code, "51");
    }),
    ("A-delete-email", link_sent),
    ("A-delete-scheduled", scheduled),
    ("A-delete-cancel", |s| {
        link_sent(s);
        super::super::ask(s, Dialog::DeletionPassword(DeletionAsk::Cancel));
    }),
    ("A-delete-undo", |s| {
        scheduled(s);
        super::super::ask(s, Dialog::DeletionPassword(DeletionAsk::Undo));
    }),
];
