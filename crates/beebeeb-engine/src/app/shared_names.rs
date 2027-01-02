//! The names of the approved incoming folders the sync side has not read: asked apart from the lists of Shared
//! ([`Engine::shared_folder_names_for`]), so the lists never wait for them, and remembered for the session, so a
//! folder whose name stays unknown is asked again only after [`ASK_AGAIN`].
//!
//! In memory only, and only for the session they were asked in ([`Engine::forget_shared_folder_names`] lets go of
//! them; another session's first question does too).
//!
//! Must not: log a name or an id.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use serde_json::Value;

use super::shares_api::{ENCRYPTED_ITEM, INCOMING, fetch, flag, list, text};
use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::api_client::ApiClient;
use crate::auth_transport;
use crate::engine_bridge::{EngineBridge, KnownFolderName, known_shared_folder_name};

/// A folder asked for this recently is not asked again, whether its name came or not.
const ASK_AGAIN: Duration = Duration::from_secs(5 * 60);
/// How long one round of asking lasts; the folders it did not come to are asked by the next one.
const ROUND: Duration = Duration::from_secs(10);
/// How many folders are asked at once.
const AT_ONCE: usize = 4;

/// What was asked in one session, by invite.
#[derive(Default)]
pub(crate) struct SharedNames(Mutex<Asked>);

#[derive(Default)]
struct Asked {
    session: Option<SessionGeneration>,
    /// A round is on its way: one at a time.
    asking: bool,
    /// When the folder was last asked, and the name that came (this time or earlier).
    folders: HashMap<String, (Instant, Option<String>)>,
}

impl SharedNames {
    fn lock(&self) -> MutexGuard<'_, Asked> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn due(&self, session: SessionGeneration, invite: &str) -> bool {
        let held = self.lock();
        held.session != Some(session) || held.folders.get(invite).is_none_or(|(at, _)| at.elapsed() >= ASK_AGAIN)
    }

    /// Starts a round of `session`; `None`: one is on its way.
    fn start(&self, session: SessionGeneration) -> Option<Round<'_>> {
        let mut held = self.lock();
        if held.session != Some(session) {
            *held = Asked { session: Some(session), ..Asked::default() };
        }
        // Never a round built and dropped here: its drop takes the lock this holds.
        if std::mem::replace(&mut held.asking, true) {
            return None;
        }
        Some(Round { names: self, session })
    }
}

/// A round of asking. What it notes goes nowhere once another session's took its place.
struct Round<'a> {
    names: &'a SharedNames,
    session: SessionGeneration,
}

impl Round<'_> {
    fn note(&self, note: impl FnOnce(&mut Asked)) {
        let mut held = self.names.lock();
        if held.session == Some(self.session) {
            note(&mut held);
        }
    }
    /// Before it is asked: an answer that never comes counts as asked too. A name it had stays.
    fn asked(&self, invite: &str) {
        self.note(|held| held.folders.entry(invite.to_string()).or_insert((Instant::now(), None)).0 = Instant::now());
    }
    fn named(&self, invite: &str, name: String) {
        self.note(|held| drop(held.folders.insert(invite.to_string(), (Instant::now(), Some(name)))));
    }
}

impl Drop for Round<'_> {
    fn drop(&mut self) {
        self.note(|held| held.asking = false);
    }
}

/// The approved folders of an incoming list: invite, item and row.
fn approved_folders(incoming: &Value) -> Vec<(&str, &str, &Value)> {
    list(incoming, "invites")
        .filter(|i| text(i, "status") == Some("approved") && flag(i, "is_folder_share"))
        .filter_map(|i| Some((text(i, "id")?, text(i, "file_id")?, i)))
        .collect()
}

impl<C: CredentialStores> Engine<C> {
    /// The names of the approved incoming folders of `incoming`, by invite, as this computer has them now: the one
    /// the sync side read, else the one asked for earlier in this session. And whether some are to be asked
    /// ([`Self::shared_folder_names_for`]). Asks nobody.
    pub(super) fn folder_names_here(
        &self,
        session: SessionGeneration,
        incoming: &Value,
    ) -> (HashMap<String, String>, bool) {
        let mut names = self.shared_folder_names_known(session);
        let folders = approved_folders(incoming);
        if folders.is_empty() {
            return (names, false);
        }
        // Without the local state none can be asked. Read-only: it never waits for the sync engine's writes.
        let Some(state) = self.local_state().ok().filter(|state| state.session() == session) else {
            return (names, false);
        };
        let mut due = false;
        let read = state.with_shared(|db| {
            for (invite, item, _) in folders {
                match known_shared_folder_name(&db, item) {
                    KnownFolderName::Named(name) => drop(names.insert(invite.to_string(), name)),
                    // Unreadable too: the sync side says so as well when it could not fetch the keys for a moment.
                    KnownFolderName::Unreadable | KnownFolderName::NotRead => {
                        due |= self.shared_names.due(session, invite);
                    }
                }
            }
        });
        // The session moved while it was read: the overview is dropped by its own check too.
        if read.is_err() {
            names.clear();
        }
        (names, due && read.is_ok())
    }

    /// The folder names asked for so far in the session `session`, by invite. In memory, never waits.
    pub fn shared_folder_names_known(&self, session: SessionGeneration) -> HashMap<String, String> {
        let held = self.shared_names.lock();
        if held.session != Some(session) {
            return HashMap::new();
        }
        let named = held.folders.iter().filter_map(|(invite, (_, name))| Some((invite.clone(), name.clone()?)));
        named.collect()
    }

    /// Asks Beebeeb for the names [`SharesOverview::folder_names_due`](super::shares_api::SharesOverview) speaks of,
    /// for the session `session`; `true`: some came ([`Self::shared_folder_names_known`]). One round at a time: a call
    /// during another answers `false` at once. BLOCKS, for a worker that already handed the lists over.
    pub fn shared_folder_names_for(&self, session: SessionGeneration) -> bool {
        let Some((token, key, _, now)) = self.share_session() else {
            return false;
        };
        if now != session || !self.session_is_still(session, &key) {
            return false;
        }
        let Some(round) = self.shared_names.start(session) else {
            return false;
        };
        let Ok(client) = auth_transport::client_for(&self.config.api_base) else {
            return false;
        };
        // Read again: the rows hold sealed keys, which no overview carries.
        let base = self.config.api_base.trim_end_matches('/');
        let Ok(incoming) = self.runtime.block_on(fetch(base, &client, &token, INCOMING)) else {
            return false;
        };
        // What opening a folder would remember is left to the next sync pass (`AccountScope::remember_custody`).
        let Some(state) = self.local_state().ok().filter(|state| state.session() == session) else {
            return false;
        };
        let read = state.with_shared(|db| {
            let mut unread = approved_folders(&incoming);
            unread.retain(|(invite, item, _)| {
                !matches!(known_shared_folder_name(&db, item), KnownFolderName::Named(_))
                    && self.shared_names.due(session, invite)
            });
            if unread.is_empty() {
                return false;
            }
            let api = Arc::new(ApiClient::new(self.config.api_base.clone(), token.to_string(), *key));
            let bridge = EngineBridge::new(self.identity, db, api);
            let (bridge, round) = (&bridge, &round);
            let mut came = false;
            self.runtime.block_on(async {
                let mut opened = futures_util::stream::iter(unread)
                    .map(|(invite, _, row)| async move {
                        round.asked(invite);
                        (invite, bridge.incoming_folder_name(row).await)
                    })
                    .buffer_unordered(AT_ONCE);
                let all = async {
                    while let Some((invite, name)) = opened.next().await {
                        let name = match name {
                            KnownFolderName::Named(name) => name,
                            KnownFolderName::Unreadable => ENCRYPTED_ITEM.to_string(),
                            // Beebeeb was not reached: still opening, and asked again later.
                            KnownFolderName::NotRead => continue,
                        };
                        round.named(invite, name);
                        came = true;
                    }
                };
                let _ = tokio::time::timeout(ROUND, all).await;
            });
            came
        });
        read.unwrap_or(false)
    }

    /// Lets go of every name asked for (the window left the session).
    pub fn forget_shared_folder_names(&self) {
        *self.shared_names.lock() = Asked::default();
    }
}
