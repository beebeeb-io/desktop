//! The Security page's two reads, decoded from the bodies the server itself pins (`beebeeb-api/tests/it/
//! account_device_security_shapes.rs`: C1 for the score and its `honest` block, C3 for the Security read, P1 for the
//! date). The bodies are fixtures in `tests/fixtures/`; a value the server does not record is `null` there and `None`
//! here, never a false, a zero or a made-up day.

use super::*;

const SCORE: &str = include_str!("../../../tests/fixtures/security-score-api.json");
const SCORE_EVERYTHING: &str = include_str!("../../../tests/fixtures/security-score-api-everything.json");
const SCORE_FAILED_READ: &str = include_str!("../../../tests/fixtures/security-score-api-failed-read.json");
const SECURITY: &str = include_str!("../../../tests/fixtures/security-api.json");
const SECURITY_NO_DATE: &str = include_str!("../../../tests/fixtures/security-api-no-date.json");

fn keys_of(score: &SecurityScore) -> Vec<(&str, bool)> {
    score.factors.iter().map(|f| (f.key.as_str(), f.satisfied)).collect()
}

#[test]
fn the_score_reads_with_the_honest_block_beside_the_released_fields() {
    let score: SecurityScore = serde_json::from_str(SCORE).unwrap();
    // The released fields, exactly as released clients get them.
    assert_eq!((score.score, score.max, score.label.as_str()), (2, Some(3), "Good"));
    assert_eq!(
        keys_of(&score),
        [
            ("email_verified", true),
            ("two_factor_enabled", false),
            ("all_devices_recognized", true)
        ]
    );
    // What the server really knows, beside them: not a recognized device it cannot vouch for, no authenticator,
    // no passkey, and a master key it cannot say was saved (`null`: not known, never `false`).
    assert_eq!(
        score.honest,
        Some(SecurityHonest {
            all_devices_recognized: None,
            totp_enabled: Some(false),
            passkey_count: Some(0),
            phrase_saved: None,
        })
    );
}

#[test]
fn an_account_the_server_vouches_for_reads_true_where_it_says_true() {
    let score: SecurityScore = serde_json::from_str(SCORE_EVERYTHING).unwrap();
    assert_eq!(
        (score.score, score.max, score.label.as_str()),
        (3, Some(3), "Excellent")
    );
    assert_eq!(
        score.honest,
        Some(SecurityHonest {
            all_devices_recognized: Some(true),
            totp_enabled: Some(true),
            passkey_count: Some(2),
            phrase_saved: Some(true),
        })
    );
}

/// The server's own fallback for a score it could not read (a failed statement): a 200 that says "Unknown", with no
/// steps and no `honest` block. It reads, and it says nothing is known.
#[test]
fn the_servers_failed_read_fallback_reads_as_nothing_known() {
    let score: SecurityScore = serde_json::from_str(SCORE_FAILED_READ).unwrap();
    assert_eq!((score.score, score.max, score.label.as_str()), (0, None, "Unknown"));
    assert!(score.factors.is_empty());
    assert_eq!(score.honest, None);
}

/// A score from a server that predates the `honest` block, or whose own read of it failed (the released fields still
/// go out then): no block, which is "not known", not an empty one.
#[test]
fn a_score_without_the_honest_block_has_none() {
    let mut body: serde_json::Value = serde_json::from_str(SCORE).unwrap();
    body.as_object_mut().unwrap().remove("honest");
    let score: SecurityScore = serde_json::from_value(body).unwrap();
    assert_eq!(score.honest, None);
    assert_eq!(score.factors.len(), 3, "the released fields are untouched");
}

/// A key the block does not carry is not said: never a zero passkeys, never an authenticator that is off.
#[test]
fn a_key_missing_from_the_honest_block_is_not_known() {
    let mut body: serde_json::Value = serde_json::from_str(SCORE).unwrap();
    body["honest"] = serde_json::json!({ "phrase_saved": true });
    let score: SecurityScore = serde_json::from_value(body).unwrap();
    assert_eq!(
        score.honest,
        Some(SecurityHonest {
            all_devices_recognized: None,
            totp_enabled: None,
            passkey_count: None,
            phrase_saved: Some(true),
        })
    );
}

#[test]
fn the_security_read_reads_the_day_the_authenticator_and_the_counts() {
    let read: AccountSecurity = serde_json::from_str(SECURITY).unwrap();
    assert_eq!(read.password_changed_at.as_deref(), Some("2026-05-04T10:00:00+00:00"));
    assert_eq!(
        read.two_factor,
        Some(AccountSecurityTwoFactor {
            totp: Some(false),
            passkeys: Some(0)
        })
    );
    assert_eq!(read.sessions_count, Some(3));
}

/// `null` is what the server says for a password set before it recorded the day, and for an account that never had
/// one: it reads as no day, and nothing in the DTO invents one.
#[test]
fn a_password_with_no_recorded_day_reads_as_none() {
    let read: AccountSecurity = serde_json::from_str(SECURITY_NO_DATE).unwrap();
    assert_eq!(read.password_changed_at, None);
    assert_eq!(
        read.two_factor,
        Some(AccountSecurityTwoFactor {
            totp: Some(true),
            passkeys: Some(2)
        })
    );
    // A body that carries nothing at all is no value either (an older server's 200 with an empty object).
    let empty: AccountSecurity = serde_json::from_str("{}").unwrap();
    assert_eq!(
        empty,
        AccountSecurity {
            password_changed_at: None,
            two_factor: None,
            sessions_count: None
        }
    );
}
