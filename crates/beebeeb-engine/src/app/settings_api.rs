//! The account's own settings on Beebeeb, for a host without a UI toolkit (the native Settings panes): where new
//! files are stored, the account's notifications, and which alerts the account sends.
//!
//! Every method BLOCKS on the handle's runtime, as every method of the handle does: call it from a worker thread,
//! never from the UI thread (task 2470 W5).
//!
//! One path for all of them ([`Engine::account_call`]): the session's token moves into an [`ApiClient`] of its own
//! for that one call, and the client wipes it when the call is done. The vault key is not handed over: none of these
//! calls decrypts anything. A failure is an [`AccountCallError`], a kind with fixed words: never a server's body, an
//! address, a token or reqwest's own text.
//!
//! Writes account state: [`Engine::set_storage_region_for`], [`Engine::set_notification_preferences_for`] and
//! [`Engine::mark_notifications_read_for`], each for the session the host names (the session of the press) and no
//! other: a session that moved on sends nothing. Their forms without a session exist in test builds only. The
//! others only read. Must not: log anything a call sends or receives.

use std::future::Future;

use zeroize::Zeroizing;

use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::account_dto::{
    NotificationList, NotificationPreferences, NotificationPreferencesUpdate, SetPreferredRegionResponse,
    UserRegionResponse,
};
use crate::api_client::{ApiClient, DesktopApiError};

/// Why a call about the account's settings did not answer. Fixed words only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountCallError {
    /// No session in memory: signed out, or locked.
    NotSignedIn,
    /// Beebeeb could not be reached, or did not answer in time.
    Offline,
    /// Beebeeb no longer accepts this session (it answered 401).
    SessionEnded,
    /// Beebeeb was not there to answer, though something in between did: a gateway's 502, 503 or 504
    /// (`password::is_gateway_down`), or a 429 (too many at once). Said as an error, and asked again
    /// ([`Self::asks_again`]).
    Unavailable,
    /// Beebeeb answered with an error.
    ServerError,
    /// Beebeeb's answer did not read as the expected shape.
    Unreadable,
}

impl AccountCallError {
    /// The kind in a few words, for a log line or a host's own sentence.
    // words for the log
    pub fn words(self) -> &'static str {
        match self {
            Self::NotSignedIn => "not signed in",
            Self::Offline => "offline",
            Self::SessionEnded => "the session ended",
            Self::Unavailable => "the server is not available",
            Self::ServerError => "the server answered with an error",
            Self::Unreadable => "the server's answer could not be read",
        }
    }

    /// A read that failed this way got no answer about what it asked: a host asks it again once Beebeeb was reached.
    /// `NotSignedIn` is one while the session is open (a session step held it for a moment). A session that ended, a
    /// refusal and an answer that does not read are answers, and are not asked again.
    pub fn asks_again(self) -> bool {
        match self {
            Self::NotSignedIn | Self::Offline | Self::Unavailable => true,
            Self::SessionEnded | Self::ServerError | Self::Unreadable => false,
        }
    }
}

impl std::fmt::Display for AccountCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.words())
    }
}

impl std::error::Error for AccountCallError {}

impl<C: CredentialStores> Engine<C> {
    /// Where the account stores new files, and the places it can choose from (`GET /api/v1/me/region`). By country,
    /// never a city (`account_dto::region`).
    pub fn storage_region(&self) -> Result<UserRegionResponse, AccountCallError> {
        self.account_call(|api| async move { api.account_region().await })
    }

    /// WRITES: store where new files go (`PUT /api/v1/me/region`): `preferred_region` is a choice's id as the list
    /// names it (`europe`, a country), `region_strict` is "only store in this country". The server replaces the
    /// whole choice, so a caller sends both. Sent under whatever session is in memory when it runs, so it is in
    /// test builds only: a host uses [`Engine::set_storage_region_for`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_storage_region(
        &self,
        preferred_region: Option<&str>,
        region_strict: Option<bool>,
    ) -> Result<SetPreferredRegionResponse, AccountCallError> {
        let preferred_region = preferred_region.map(str::to_string);
        self.account_call(move |api| async move {
            api.set_preferred_region(preferred_region.as_deref(), region_strict)
                .await
        })
    }

    /// WRITES: [`Engine::set_storage_region`], for the session a person chose under and no other. `session` is
    /// [`Engine::session_turn`] as the host read it AT THE PRESS (on its window's thread, before any worker
    /// started). A session that moved on since (a lock, a sign-out, another sign-in, even back to the same
    /// account): [`AccountCallError::NotSignedIn`], and nothing is sent. A host with a window uses this form: where
    /// an account's files are stored is never changed by a choice made under another session.
    pub fn set_storage_region_for(
        &self,
        session: SessionGeneration,
        preferred_region: Option<&str>,
        region_strict: Option<bool>,
    ) -> Result<SetPreferredRegionResponse, AccountCallError> {
        let preferred_region = preferred_region.map(str::to_string);
        self.account_call_for(session, move |api| async move {
            api.set_preferred_region(preferred_region.as_deref(), region_strict)
                .await
        })
    }

    /// The account's notifications, newest first, and how many are unread (`GET /api/v1/notifications`).
    pub fn notifications(&self) -> Result<NotificationList, AccountCallError> {
        self.account_call(|api| async move { api.notifications().await })
    }

    /// Which alerts the account sends (`GET /api/v1/notifications/preferences`).
    pub fn notification_preferences(&self) -> Result<NotificationPreferences, AccountCallError> {
        self.account_call(|api| async move { api.notification_preferences().await })
    }

    /// WRITES: change some of the account's alert switches (`PUT /api/v1/notifications/preferences`); a switch
    /// `update` leaves out keeps its value. The answer is the server's whole set after the change. Sent under
    /// whatever session is in memory when it runs, so it is in test builds only: a host uses
    /// [`Engine::set_notification_preferences_for`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_notification_preferences(
        &self,
        update: &NotificationPreferencesUpdate,
    ) -> Result<NotificationPreferences, AccountCallError> {
        let update = update.clone();
        self.account_call(move |api| async move { api.update_notification_preferences(&update).await })
    }

    /// WRITES: [`Engine::set_notification_preferences`], for the session a person pressed under and no other.
    /// `session` is [`Engine::session_turn`] as the host read it AT THE PRESS (on its window's thread, before any
    /// worker started). A session that moved on since (a lock, a sign-out, another sign-in, even back to the same
    /// account): [`AccountCallError::NotSignedIn`], and nothing is sent.
    pub fn set_notification_preferences_for(
        &self,
        session: SessionGeneration,
        update: &NotificationPreferencesUpdate,
    ) -> Result<NotificationPreferences, AccountCallError> {
        let update = update.clone();
        self.account_call_for(session, move |api| async move {
            api.update_notification_preferences(&update).await
        })
    }

    /// WRITES: [`Engine::mark_notifications_read`], for the session whose page showed these ids and no other
    /// (`session` as in [`Engine::set_notification_preferences_for`]).
    pub fn mark_notifications_read_for(
        &self,
        session: SessionGeneration,
        ids: &[String],
    ) -> Result<(), AccountCallError> {
        let ids = ids.to_vec();
        self.account_call_for(session, move |api| async move {
            for id in &ids {
                api.mark_notification_read(id).await?;
            }
            Ok(())
        })
    }

    /// WRITES: these notifications have been seen (`PATCH /api/v1/notifications/{id}`, one call each, in order); one
    /// the server no longer has counts as seen. Stops at the first that fails: the ones before it are marked. Sent
    /// under whatever session is in memory when it runs, so it is in test builds only: a host uses
    /// [`Engine::mark_notifications_read_for`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_notifications_read(&self, ids: &[String]) -> Result<(), AccountCallError> {
        let ids = ids.to_vec();
        self.account_call(move |api| async move {
            for id in &ids {
                api.mark_notification_read(id).await?;
            }
            Ok(())
        })
    }

    /// The one path of this file's calls: the session's token into a client of its own (wiped when the client is
    /// dropped, at the end of the call), the call on the handle's runtime against the handle's API base, and a
    /// failure as its kind. No session in memory: nothing is asked. A 401 is noted as the session's refusal
    /// ([`Engine::note_for_session`]) and a call that does not answer in [`ACCOUNT_CALL_WITHIN`] is `Offline`.
    fn account_call<T, F, Fut>(&self, call: F) -> Result<T, AccountCallError>
    where
        F: FnOnce(ApiClient) -> Fut,
        Fut: Future<Output = anyhow::Result<T>>,
    {
        let (token, session) = self
            .person_session(|current, generation| (Zeroizing::new(current.token.clone()), generation))
            .map_err(|_| AccountCallError::NotSignedIn)?;
        // No vault key: these calls decrypt nothing, so the client is given none.
        let api = ApiClient::new(self.config.api_base.clone(), token.to_string(), [0; 32]);
        drop(token);
        let mut answer = self.run_bounded(ACCOUNT_CALL_WITHIN, call(api));
        if let Err(kind) = answer.as_mut() {
            *kind = self.truth_of_failure(session, *kind)?;
        }
        self.note_for_session(session, answer.as_ref().err().copied());
        answer
    }

    /// [`Engine::account_call`] for one session only: the token is copied only while the session in memory is the
    /// one `session` names, asked with no session change half done (`AccountRuntime::while_session_is`: the
    /// session-write lock is held for the question and the copy), so the token of a later session never carries a
    /// change chosen under an earlier one. Never waits on a session change: while one is under way the answer is
    /// `NotSignedIn`, and nothing is sent. Also the Trash's restore (`app::trash_api`).
    pub(super) fn account_call_for<T, F, Fut>(&self, session: SessionGeneration, call: F) -> Result<T, AccountCallError>
    where
        F: FnOnce(ApiClient) -> Fut,
        Fut: Future<Output = anyhow::Result<T>>,
    {
        self.account_call_for_within(session, ACCOUNT_CALL_WITHIN, call)
    }

    /// [`Engine::account_call_for`] with a wait of its own, for the calls that move a lot by design: the media list of
    /// a large account (a bulk read with its own ceiling) and a speed test's rounds. Cut at [`ACCOUNT_CALL_WITHIN`]
    /// they would answer `Offline` on a slow connection although Beebeeb is answering.
    pub(super) fn account_call_for_within<T, F, Fut>(
        &self,
        session: SessionGeneration,
        within: std::time::Duration,
        call: F,
    ) -> Result<T, AccountCallError>
    where
        F: FnOnce(ApiClient) -> Fut,
        Fut: Future<Output = anyhow::Result<T>>,
    {
        // A session mutex a panic poisoned: nothing is sent (as before the helper, which reads through poison).
        // A locked screen sends nothing for a person (core's `call_may_run`), as a session that is not there.
        if self.acct.session.is_poisoned() {
            return Err(AccountCallError::NotSignedIn);
        }
        let token = self
            .person_session(|current, generation| (generation == session).then(|| current.token.clone()))
            .ok()
            .flatten()
            .ok_or(AccountCallError::NotSignedIn)?;
        let api = ApiClient::new(self.config.api_base.clone(), token, [0; 32]);
        let mut answer = self.run_bounded(within, call(api));
        if let Err(kind) = answer.as_mut() {
            *kind = self.truth_of_failure(session, *kind)?;
        }
        // Only while the session in memory is still `session`: a late answer never counts for the next one.
        self.note_for_session(session, answer.as_ref().err().copied());
        answer
    }

    /// Runs one account call on the handle's runtime for at most `within` ([`ACCOUNT_CALL_WITHIN`] for a page's read):
    /// one that has not answered by then is `Offline` (a failed read with Try again), never a page left on "Loading".
    /// A failure is its kind.
    pub(super) fn run_bounded<T, Fut>(&self, within: std::time::Duration, call: Fut) -> Result<T, AccountCallError>
    where
        Fut: Future<Output = anyhow::Result<T>>,
    {
        self.runtime.block_on(async {
            match tokio::time::timeout(within, call).await {
                Ok(answer) => answer.map_err(|error| kind_of(&error)),
                Err(_) => Err(AccountCallError::Offline),
            }
        })
    }
}

/// How long an account call waits for Beebeeb before it is a failed call (`Offline`).
pub(super) const ACCOUNT_CALL_WITHIN: std::time::Duration = std::time::Duration::from_secs(20);
/// The wait of a call that moves a lot by design (`account_call_for_within`): past the API client's own ceiling for a
/// bulk read (15 minutes), so the client's limits decide, not this one.
pub(super) const LONG_CALL_WITHIN: std::time::Duration = std::time::Duration::from_secs(16 * 60);

/// The kind of a failed call, read from the error's chain (never its text). Also the Trash listing's
/// (`app::trash_api`).
pub(super) fn kind_of(error: &anyhow::Error) -> AccountCallError {
    for cause in error.chain() {
        if let Some(api) = cause.downcast_ref::<DesktopApiError>() {
            return match api {
                DesktopApiError::HttpStatus { status, .. } => status_kind(status.as_u16()),
                DesktopApiError::Transport(error) => transport_kind(error),
                DesktopApiError::InvalidCountResponse | DesktopApiError::InvalidListResponse => AccountCallError::Unreadable,
                _ => AccountCallError::ServerError,
            };
        }
        if let Some(error) = cause.downcast_ref::<reqwest::Error>() {
            return transport_kind(error);
        }
        if cause.downcast_ref::<serde_json::Error>().is_some() {
            return AccountCallError::Unreadable;
        }
    }
    AccountCallError::ServerError
}

pub(super) fn transport_kind(error: &reqwest::Error) -> AccountCallError {
    match error.status() {
        Some(status) => status_kind(status.as_u16()),
        // The body came in whole and is not the expected shape. A body cut off on the way is a lost connection.
        None if std::error::Error::source(error).is_some_and(|why| why.is::<serde_json::Error>()) => {
            AccountCallError::Unreadable
        }
        None => AccountCallError::Offline,
    }
}

/// The kind of an answer with an error status.
pub(super) fn status_kind(status: u16) -> AccountCallError {
    match status {
        401 => AccountCallError::SessionEnded,
        429 => AccountCallError::Unavailable,
        _ if crate::signin::password::is_gateway_down(status) => AccountCallError::Unavailable,
        _ => AccountCallError::ServerError,
    }
}

#[cfg(test)]
mod kind_tests {
    use super::*;

    #[test]
    fn only_a_question_beebeeb_did_not_answer_is_asked_again() {
        for status in [429, 502, 503, 504] {
            assert_eq!(status_kind(status), AccountCallError::Unavailable, "{status}");
            assert!(status_kind(status).asks_again(), "{status}");
        }
        for status in [400, 401, 402, 403, 404, 409, 500] {
            assert!(!status_kind(status).asks_again(), "{status}");
        }
        assert!(AccountCallError::Offline.asks_again());
        assert!(!AccountCallError::Unreadable.asks_again());
    }
}
