//! What the Security page draws from Beebeeb's two answers (`account_security.rs`): the bodies the server's own tests
//! pin (the engine's fixtures), decoded by the engine's DTOs and turned into the page's values. Pure: nothing is
//! asked here. The same bodies are what the source's tests serve (`account_tests_security.rs`).

use beebeeb_engine::account_dto::{AccountSecurity, SecurityScore};
use chrono::{FixedOffset, TimeZone};

use super::*;

const SCORE: &str = include_str!("../../../../crates/beebeeb-engine/tests/fixtures/security-score-api.json");
const SCORE_EVERYTHING: &str =
    include_str!("../../../../crates/beebeeb-engine/tests/fixtures/security-score-api-everything.json");
const SCORE_FAILED_READ: &str =
    include_str!("../../../../crates/beebeeb-engine/tests/fixtures/security-score-api-failed-read.json");
const SECURITY: &str = include_str!("../../../../crates/beebeeb-engine/tests/fixtures/security-api.json");
const SECURITY_NO_DATE: &str =
    include_str!("../../../../crates/beebeeb-engine/tests/fixtures/security-api-no-date.json");

/// A moment of this zone: UTC, or `east` hours ahead of it.
fn at(east: i32, (y, m, d): (i32, u32, u32), hour: u32) -> DateTime<FixedOffset> {
    FixedOffset::east_opt(east * 3600)
        .unwrap()
        .with_ymd_and_hms(y, m, d, hour, 0, 0)
        .unwrap()
}

fn score(text: &str) -> SecurityScore {
    serde_json::from_str(text).expect("the server's body reads")
}

fn security(text: &str) -> AccountSecurity {
    serde_json::from_str(text).expect("the server's body reads")
}

/// The page's values from the server's bodies, on 15 December 2026.
fn values(score_body: &str, security_body: &str, profile: Option<bool>) -> Values {
    values_of(
        Some(&security(security_body)),
        Some(&score(score_body)),
        profile,
        at(0, (2026, 12, 15), 12),
    )
}

/// The steps as the page counts them: which, and whether each is done.
fn counted(values: &Values) -> Vec<(FactorKind, bool)> {
    values
        .factors
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|f| (f.kind, f.done))
        .collect()
}

#[test]
fn a_verified_mailbox_and_nothing_else_is_one_step_done_and_two_to_do() {
    let said = values(SCORE, SECURITY, None);
    assert_eq!(
        counted(&said),
        [
            (FactorKind::EmailVerified, true),
            (FactorKind::TwoFactor, false),
            (FactorKind::Passkeys, false)
        ],
        "what Beebeeb can say yes or no to; the master key and the devices are not counted when it says `null`, and \
         the password's strength is not counted at all: it never sees the password"
    );
    // What is left to do is said in the page's words, each with its own button (`FactorKind::fix_label`).
    let to_do: Vec<&str> = said
        .factors
        .iter()
        .flatten()
        .filter(|f| !f.done)
        .map(|f| f.says.as_str())
        .collect();
    assert_eq!(to_do, ["Add a second factor", "Add a passkey"]);
    assert_eq!(said.two_factor, Some(false));
    assert_eq!(said.passkeys, Some(0));
    assert_eq!(said.password_changed.as_deref(), Some("on 4 May 2026"));
}

#[test]
fn what_the_server_vouches_for_counts_as_done_and_a_password_with_no_day_stays_unsaid() {
    let said = values(SCORE_EVERYTHING, SECURITY_NO_DATE, None);
    assert_eq!(
        counted(&said),
        [
            (FactorKind::EmailVerified, true),
            (FactorKind::TwoFactor, true),
            (FactorKind::RecoveryPhraseSaved, true),
            (FactorKind::Passkeys, true),
            (FactorKind::Sessions, true)
        ]
    );
    assert_eq!((said.two_factor, said.passkeys), (Some(true), Some(2)));
    assert_eq!(said.password_changed, None, "the server said `null`: no day is made up");
    let passkeys = said.factors.iter().flatten().find(|f| f.kind == FactorKind::Passkeys);
    assert_eq!(passkeys.map(|f| f.says.as_str()), Some("2 passkeys"));
}

/// The profile's mark is what the row says (and it is read again at once after a change), so the step says the same:
/// the card and the row never disagree.
#[test]
fn the_profiles_two_factor_wins_and_the_step_follows_it() {
    let said = values(SCORE, SECURITY, Some(true));
    assert_eq!(said.two_factor, Some(true));
    assert!(counted(&said).contains(&(FactorKind::TwoFactor, true)));
    // And when the profile does not say, Beebeeb's own Security read does.
    assert_eq!(values(SCORE_EVERYTHING, SECURITY_NO_DATE, None).two_factor, Some(true));
}

/// The server's fallback for a score it could not read: 200, "Unknown", no steps, no honest block. There is no score
/// (a mailbox nobody said is not "verified"), and what the Security read says is still said.
#[test]
fn a_score_the_server_could_not_read_is_no_score_and_the_security_read_still_says_its_part() {
    let said = values(SCORE_FAILED_READ, SECURITY, None);
    assert_eq!(said.factors, None);
    assert_eq!(said.passkeys, Some(0), "from the Security read");
    assert_eq!(said.two_factor, Some(false), "from the Security read");
    assert_eq!(said.password_changed.as_deref(), Some("on 4 May 2026"));
}

#[test]
fn no_score_when_a_step_beebeeb_must_say_yes_or_no_to_is_missing() {
    // The mailbox missing from the score's steps.
    let mut without_mailbox = score(SCORE);
    without_mailbox.factors.retain(|f| f.key != "email_verified");
    let said = values_of(
        Some(&security(SECURITY)),
        Some(&without_mailbox),
        None,
        at(0, (2026, 12, 15), 12),
    );
    assert_eq!(said.factors, None);
    // Neither read gives the passkeys.
    let mut no_count = score(SCORE);
    no_count.honest.as_mut().unwrap().passkey_count = None;
    let mut no_two_factor = security(SECURITY);
    no_two_factor.two_factor = None;
    let said = values_of(Some(&no_two_factor), Some(&no_count), None, at(0, (2026, 12, 15), 12));
    assert_eq!((said.passkeys, said.factors), (None, None));
    // Only one of the two answered: the part that did not is unsaid, never zero.
    assert_eq!(values_of(None, None, None, at(0, (2026, 12, 15), 12)).factors, None);
    let alone = values_of(None, Some(&score(SCORE)), None, at(0, (2026, 12, 15), 12));
    assert_eq!((alone.password_changed, alone.passkeys), (None, Some(0)));
}

#[test]
fn a_count_below_zero_is_no_count() {
    let mut odd = score(SCORE);
    odd.honest.as_mut().unwrap().passkey_count = Some(-1);
    let mut odd_security = security(SECURITY);
    odd_security.two_factor.as_mut().unwrap().passkeys = Some(-1);
    let said = values_of(Some(&odd_security), Some(&odd), None, at(0, (2026, 12, 15), 12));
    assert_eq!(said.passkeys, None);
}

#[test]
fn the_day_of_the_password_is_said_in_the_days_of_this_zone_and_never_ahead_of_itself() {
    let changed = "2026-12-14T09:41:12.123456+00:00";
    // Always the date, in the frames' format ("Changed on 14 Dec 2026"), never "today" or "yesterday".
    assert_eq!(
        when_words(changed, at(0, (2026, 12, 14), 20)).as_deref(),
        Some("on 14 Dec 2026")
    );
    assert_eq!(
        when_words(changed, at(0, (2026, 12, 15), 8)).as_deref(),
        Some("on 14 Dec 2026")
    );
    assert_eq!(
        when_words(changed, at(0, (2026, 12, 16), 8)).as_deref(),
        Some("on 14 Dec 2026")
    );
    assert_eq!(
        when_words("2026-05-04T10:00:00+00:00", at(0, (2027, 3, 1), 8)).as_deref(),
        Some("on 4 May 2026"),
        "a day of the year before says the year"
    );
    // 23:30 UTC on the 14th is already the 15th two hours east of it.
    assert_eq!(
        when_words("2026-12-14T23:30:00+00:00", at(2, (2026, 12, 15), 8)).as_deref(),
        Some("today"),
        "the days are this zone's"
    );
    // A day that has not come yet by this PC's clock is the date, never "today".
    assert_eq!(
        when_words(changed, at(0, (2026, 12, 13), 8)).as_deref(),
        Some("on 14 Dec 2026")
    );
    assert_eq!(when_words("not a time", at(0, (2026, 12, 15), 8)), None);
    assert_eq!(when_words("", at(0, (2026, 12, 15), 8)), None);
}

/// The line a read leaves says which parts are known and carries nothing else: no date, no count, no word of the
/// server's.
#[test]
fn the_line_a_read_writes_is_booleans_only() {
    let said = values(SCORE, SECURITY, None);
    let line = read_line(true, true, &said);
    assert_eq!(
        line,
        "security: read whole=true score=true steps=true password_changed=true passkeys=true two_factor=true"
    );
    // Nothing known: every part says false.
    let nothing = values_of(None, None, None, at(0, (2026, 12, 15), 12));
    assert_eq!(
        read_line(false, false, &nothing),
        "security: read whole=false score=false steps=false password_changed=false passkeys=false two_factor=false"
    );
    assert!(!line.chars().any(|c| c.is_ascii_digit()), "no number, no date: {line}");
}
