//! Scenes of the Security page (`--scene A-security`, named after the design frame without size and theme).
//! `A-win-security` is the same scene rendered with `--skin win`; the 960 and dark frames are the same scene at another
//! size and theme. Fixture data only: the board's account, with the numbers the design frames draw.

use crate::frames::account::app_lock_password::PasswordOffer;
use crate::frames::account::source::{BoardAccount, Count, FactorKind, SecurityFacts};
use crate::ui::gate::Scene;
use crate::State;

/// What the design frames say of the account: the password changed on 14 Dec 2026, 7 of 8 backup codes left, two
/// passkeys, five signed in.
fn design(all: SecurityFacts) -> SecurityFacts {
    SecurityFacts {
        password_changed: Some("on 14 Dec 2026".into()),
        backup_codes: Some((7, 8)),
        passkeys: Some(2),
        sessions: Count::Known(5),
        ..all
    }
}

/// A-security-todo: everything but two-factor is done (6 of 7).
fn todo(all: SecurityFacts) -> SecurityFacts {
    let all = design(all);
    SecurityFacts {
        two_factor: Some(false),
        backup_codes: None,
        factors: all.factors.map(|factors| {
            factors
                .into_iter()
                .map(|mut f| {
                    if f.kind == FactorKind::TwoFactor {
                        f.done = false;
                        f.says = "Add a second factor".into();
                    }
                    f
                })
                .collect()
        }),
        ..all
    }
}

/// A-security-loading: nothing read yet, a read is out.
fn loading(_: SecurityFacts) -> SecurityFacts {
    SecurityFacts {
        reading: true,
        ..SecurityFacts::unknown()
    }
}

/// A-security-offline: Beebeeb cannot be reached; what this PC knows itself (app lock) stays.
fn offline(all: SecurityFacts) -> SecurityFacts {
    SecurityFacts {
        app_lock: all.app_lock,
        ..SecurityFacts::unknown()
    }
}

/// A-security-unlocked: app lock off, so no delay row.
fn unlocked(all: SecurityFacts) -> SecurityFacts {
    let all = design(all);
    SecurityFacts {
        app_lock: Some((false, "5 min".into())),
        ..all
    }
}

/// A-security-lock-refused and -lock-password: turning app lock off was not confirmed; the password can.
fn refused(all: SecurityFacts) -> SecurityFacts {
    SecurityFacts {
        app_lock_password: Some(PasswordOffer {
            turning_off: true,
            not_set_up: false,
            checking: false,
            said: None,
        }),
        ..design(all)
    }
}

fn open(s: &mut State, facts: fn(SecurityFacts) -> SecurityFacts, offline: bool) {
    super::super::security_overview::render_as_offline(offline);
    s.account.source = Some(Box::new(BoardAccount::new().knowing(facts)));
    super::super::go(s, "DW-A52");
}

pub const SCENES: &[Scene<State>] = &[
    ("A-security", |s| open(s, design, false)),
    ("A-security-todo", |s| open(s, todo, false)),
    ("A-security-loading", |s| open(s, loading, false)),
    ("A-security-offline", |s| open(s, offline, true)),
    ("A-security-unlocked", |s| {
        open(s, unlocked, false);
        s.shell.set_hide_from_capture(true);
    }),
    ("A-security-lock-menu", |s| {
        open(s, design, false);
        super::super::go(s, "DW-0716");
    }),
    ("A-security-lock-refused", |s| open(s, refused, false)),
    ("A-security-lock-password", |s| {
        open(s, refused, false);
        super::super::app_lock_password::open(s);
    }),
];
