//! A 401 never ends a session by itself (review of task drive-complete-mac-271). Beebeeb answers 401 for a session it
//! deleted, and also for a locked account at a step-up's first request, a session too old for a confirmation, a
//! passphrase it asks for and a confirmation that does not match. So every feed that sees a 401 (an account call, a
//! step-up start, the password change, the device registration, the heartbeat, the sync tick) is CONFIRMED with ONE
//! `GET /api/v1/auth/me` made with the session's CURRENT token:
//!
//! - 401: the session itself is refused, and it is held as ended now (`AuthHealth::note_confirmed_refusal`);
//! - 2xx: the 401 was about something else, nothing is noted;
//! - no answer (offline, a timeout, a 5xx): not ended; a runner's 401 stays suspect and is asked again
//!   ([`ASK_AGAIN_AFTER`]), an account call's 401 is asked again with the next feed.
//!
//! The engine's own account calls confirm at once ([`Engine::confirm_account_refusal`]). The runner's feeds only make
//! the session suspect (`AuthHealth::suspect`), and the session watcher confirms ([`Engine::confirm_suspected_refusal`]):
//! the answer counts only while the token that was asked is still the session's, and a runner whose token is no longer
//! the session's (a password change replaced it) never makes the session suspect for good.
//!
//! Must not: log a token; ask anything while no session is in memory; end a session on an answer for a token that
//! is no longer the session's.

use std::time::Duration;

use zeroize::Zeroizing;

use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::api_client::ApiClient;
use crate::runner::{is_session_refusal, token_fingerprint};

/// How long the confirming question may take before it is "no answer".
pub(super) const CONFIRM_WITHIN: Duration = Duration::from_secs(5);

/// A suspicion nobody could answer (offline, a 5xx) is asked again no sooner than this.
pub(super) const ASK_AGAIN_AFTER: Duration = Duration::from_secs(5);

/// What Beebeeb said to `GET /api/v1/auth/me` for one token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MeAnswer {
    /// 2xx: the session is accepted.
    Accepted,
    /// 401: the session itself is refused.
    Refused,
    /// Offline, a timeout, a 5xx, a 403 ...: nothing is known.
    NoAnswer,
}

/// Ask `GET /api/v1/auth/me` with `token`. No vault key: the question decrypts nothing.
pub(super) async fn ask_me(api_base: &str, token: &str) -> MeAnswer {
    let api = ApiClient::new(api_base.to_string(), token.to_string(), [0; 32]);
    let answer = tokio::time::timeout(CONFIRM_WITHIN, api.session_check()).await;
    drop(api);
    match answer {
        Ok(Ok(())) => MeAnswer::Accepted,
        Ok(Err(error)) if is_session_refusal(&error) => MeAnswer::Refused,
        _ => MeAnswer::NoAnswer,
    }
}

impl<C: CredentialStores> Engine<C> {
    /// Confirm a 401 that an account call of the session `session` got (blocks on the engine's runtime: not from a
    /// task of it). Only while the session in memory is still `session`; `false`: it moved on, nothing was noted.
    pub(super) fn confirm_account_refusal(&self, session: SessionGeneration) -> bool {
        let Some(token) = self
            .acct
            .while_session_is(&self.writes, session, |s| Zeroizing::new(s.token.clone()))
        else {
            return false;
        };
        let answer = self.runtime.block_on(ask_me(&self.config.api_base, &token));
        self.note_me_answer(session, &token, answer)
    }

    /// The same, in a task of the engine's runtime (the password change's legs).
    pub(super) async fn confirm_account_refusal_async(&self, session: SessionGeneration, token: &str) -> MeAnswer {
        let answer = ask_me(&self.config.api_base, token).await;
        self.note_me_answer(session, token, answer);
        answer
    }

    /// Note what `GET /auth/me` said for `token`, only while it is still the session `session`'s token.
    fn note_me_answer(&self, session: SessionGeneration, token: &str, answer: MeAnswer) -> bool {
        self.acct
            .while_session_is(&self.writes, session, |s| {
                if s.token.as_str() != token {
                    return;
                }
                match answer {
                    MeAnswer::Refused => self.acct.auth_health.note_confirmed_refusal(),
                    MeAnswer::Accepted => self.acct.auth_health.note_result(None),
                    MeAnswer::NoAnswer => {}
                }
            })
            .is_some()
    }

    /// Confirm a 401 that the sync runner's feeds left suspect (see the module's doc). Does nothing while none is
    /// waiting. A suspicion about a token that is no longer the session's, or with no session in memory, is dropped
    /// without asking. Blocks on the engine's runtime: the session watcher's thread calls it.
    pub(super) fn confirm_suspected_refusal(&self) {
        let health = &self.acct.auth_health;
        let Some(fingerprint) = health.suspect() else {
            return;
        };
        let current = {
            let session = self.acct.session.lock().unwrap_or_else(|p| p.into_inner());
            session
                .as_ref()
                .map(|s| (Zeroizing::new(s.token.clone()), self.acct.session_generation()))
        };
        let Some((token, turn)) = current else {
            health.clear_suspect();
            return;
        };
        if fingerprint != 0 && fingerprint != token_fingerprint(&token) {
            tracing::debug!("refusal: dropped, the token it was about is no longer the session's");
            health.clear_suspect();
            return;
        }
        if !health.ask_due(ASK_AGAIN_AFTER) {
            return;
        }
        let answer = self.runtime.block_on(ask_me(&self.config.api_base, &token));
        if answer == MeAnswer::Accepted {
            health.clear_suspect();
        }
        self.note_me_answer(turn, &token, answer);
    }

    /// Test builds only: the sync runner's feed of a 401, sent with `token` (what it was bound to; `None`: the
    /// session's own token, as a runner started with it would send).
    #[cfg(any(test, feature = "test-support"))]
    pub fn note_runner_refusal_for_test(&self, token: Option<&str>) {
        match token {
            Some(token) => self.acct.auth_health.bind_feed_token(token),
            None => self.acct.auth_health.unbind_feed_token(),
        }
        let refusal = anyhow::Error::from(crate::api_client::DesktopApiError::HttpStatus {
            status: reqwest::StatusCode::UNAUTHORIZED,
            snippet: String::new(),
            retry_after_secs: None,
        });
        self.acct.auth_health.note_result(Some(&refusal));
    }

    /// Test builds only: one confirming step, as the session watcher takes it (no waiting for its period).
    #[cfg(any(test, feature = "test-support"))]
    pub fn confirm_suspected_refusal_for_test(&self) {
        self.confirm_suspected_refusal();
    }
}
