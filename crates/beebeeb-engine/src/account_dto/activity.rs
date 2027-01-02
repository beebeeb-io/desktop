//! Account activity feed, security-score and Security-read DTOs.
//!
//! `AccountActivitySummary.security_score` is the label string; the numeric
//! score lives on the dedicated security-score response. What the server really
//! knows about the account's sign-in security is the score's `honest` block and
//! `GET /api/v1/account/security` ([`AccountSecurity`]): a value the server does not
//! record is `null` on the wire and `None` here, never a made-up one.

use super::*;

// ── 3. Account activity & security score ──────────────────────────────────────
//
// Server: routes/account_activity.rs (activity, score) and routes/account_devices.rs (the Security read).
// NOTE: the activity summary's `security_score` is the LABEL STRING
// ("Excellent" | "Good" | ...), not the numeric score. The numeric
// score lives on the dedicated security-score endpoint.

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AccountActivityEvent {
    pub id: String,
    /// Audit event name, e.g. "auth.login.success".
    #[serde(rename = "type")]
    pub event_type: String,
    pub description: String,
    pub category: String,
    pub outcome: String,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub country_code: Option<String>,
    /// RFC3339.
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AccountActivitySummary {
    /// RFC3339 or null.
    #[serde(default)]
    pub last_login_at: Option<String>,
    #[serde(default)]
    pub last_login_device: Option<String>,
    pub active_sessions: i64,
    pub active_shares: i64,
    /// Label string ("Excellent" | "Strong" | "Good" | "Basic" |
    /// "Vulnerable" | "unknown"), NOT the numeric score.
    pub security_score: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AccountActivity {
    pub events: Vec<AccountActivityEvent>,
    pub summary: AccountActivitySummary,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SecurityFactor {
    /// The released score's three keys: "email_verified" | "two_factor_enabled" | "all_devices_recognized". Released
    /// clients get these as they always were, with every quirk (a pending authenticator or a passkey counts as
    /// two-factor, the third is a constant `true`): a new client reads `email_verified` here and everything else from
    /// [`SecurityScore::honest`] and [`AccountSecurity`].
    pub key: String,
    pub satisfied: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SecurityScore {
    /// 0..=`max`.
    pub score: u8,
    /// 3 on the server today; optional defensively (the DB-error fallback omits it).
    #[serde(default)]
    pub max: Option<u8>,
    /// "Excellent" | "Good" | "Basic" | "Vulnerable" | "Unknown" (the last only on the DB-error fallback).
    pub label: String,
    pub factors: Vec<SecurityFactor>,
    /// What the server actually knows, beside the released fields. Absent from a server that predates it, from the
    /// DB-error fallback, and when the server's own read of it failed (the released fields still go out then).
    #[serde(default)]
    pub honest: Option<SecurityHonest>,
}

/// The score's `honest` block (`GET /api/v1/account/security-score`): `null` is "not known", never a guess. Password
/// strength and breach exposure are absent on purpose: the server never sees the password.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SecurityHonest {
    /// `true` only when the server vouches for the hardware of EVERY live session; otherwise `null`, never `false`.
    #[serde(default)]
    pub all_devices_recognized: Option<bool>,
    /// An ENABLED authenticator (a started, unconfirmed enrolment is not one).
    #[serde(default)]
    pub totp_enabled: Option<bool>,
    #[serde(default)]
    pub passkey_count: Option<i64>,
    /// `true` once the master key was confirmed with the server; otherwise `null`: an unconfirmed key may well be saved.
    #[serde(default)]
    pub phrase_saved: Option<bool>,
}

/// `GET /api/v1/account/security`: the Security page's values in one read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AccountSecurity {
    /// RFC 3339. `null`: the password was set before the server recorded the day, or the account never had one.
    #[serde(default)]
    pub password_changed_at: Option<String>,
    #[serde(default)]
    pub two_factor: Option<AccountSecurityTwoFactor>,
    /// Live sessions: the length of `GET /api/v1/account/sessions`.
    #[serde(default)]
    pub sessions_count: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AccountSecurityTwoFactor {
    /// An enabled authenticator.
    #[serde(default)]
    pub totp: Option<bool>,
    /// How many passkeys the account holds.
    #[serde(default)]
    pub passkeys: Option<i64>,
}
