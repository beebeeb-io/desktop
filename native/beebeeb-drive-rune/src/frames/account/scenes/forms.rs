//! Scenes of the `forms` page (`--scene A-<page>`, named after the design frame without size and theme). The 960
//! frames, the dark ones and `A-win-*` (`--skin win`) are the same scene at another size, theme and skin.

use crate::frames::account::form;
use crate::frames::account::source::BoardAccount;
use crate::ui::gate::Scene;
use crate::State;

/// A-email and A-email-error: the new address and the password typed, the address field in focus.
fn email(s: &mut State, address: &str) {
    super::super::open_on(s, "DW-A65");
    let f = &mut s.account.form;
    form::type_in(&mut f.email, address);
    form::type_in(&mut f.current, "............");
}

/// A-password and A-password-error: the three fields filled, the current one in focus.
fn password(s: &mut State) {
    super::super::open_on(s, "DW-A67");
    form::fill_passwords(&mut s.account.form);
    form::focus(&mut s.account.form, Some(form::CURRENT_KEY));
}

pub const SCENES: &[Scene<State>] = &[
    ("A-name", |s| super::super::open_on(s, "DW-A64")),
    ("A-email", |s| email(s, "anna.visser@northwind.studio")),
    ("A-email-error", |s| {
        email(s, "lotte@northwind.studio");
        s.account.form.problem = Some(form::Problem::EmailInUse);
    }),
    ("A-email-code", |s| {
        s.account.source = Some(Box::new(
            BoardAccount::new().changing_email_to("anna.visser@northwind.studio"),
        ));
        super::super::go(s, "DW-A65");
        form::type_in(&mut s.account.form.email, "anna.visser@northwind.studio");
        super::super::go(s, "DW-A66");
        form::type_in(&mut s.account.form.code, "4827");
    }),
    ("A-password", password),
    ("A-password-error", |s| {
        password(s);
        s.account.form.problem = Some(form::Problem::WrongPassword);
    }),
];
