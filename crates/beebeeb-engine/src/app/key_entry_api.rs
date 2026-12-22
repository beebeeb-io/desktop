//! The key entry ("Beebeeb Pass"): the account's twelve words as Pass keeps them. Settings asks whether they are
//! stored, adds them, and shows them after a proof; a new account's sealed draft is written in the background.
//!
//! The format, the sealing, the proof of the words and the merge are core's (`beebeeb_core::key_entry`,
//! `beebeeb_account::key_entry`); this module supplies the transport and the session.
//!
//! The draft holds no readable word. It is kept in the state dir until the server answers for it, and removed then,
//! at sign-out, and when the account in memory is not the one it was sealed for. It is sent after a sign-up, at the
//! first publish of each unlocked session (which covers the start), on Check again (a plan change) and when the
//! network comes back.
//!
//! The words are shown only for a [`RevealProof`]: made from a password confirmed online or from the host's Touch ID
//! or Windows Hello answer, used once, and dead after any lock, sign-out or account change.
//!
//! The methods of [`Engine`] here BLOCK on the handle's runtime: call them from a worker thread.
//!
//! Must not: log or keep a word, a key, a token or a server's body.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use beebeeb_account::key_entry::{self, KeyEntryAccount, KeyEntryDraft};
use beebeeb_account::{AccountError, AccountHttp};
use beebeeb_core::kdf::MasterKey;
use beebeeb_core::key_entry::unwrap_vault_key;
use beebeeb_core::product_keys::{Product, derive_product_key};
use zeroize::Zeroizing;

pub use beebeeb_account::key_entry::KeyEntryStatus;

use super::lock_api::LockState;
use super::lock_password_api::StartSettingRefused;
use super::{CredentialStores, Engine};
use crate::account::{AccountRuntime, SessionGeneration};

/// The sealed draft's file in the state dir.
const DRAFT_FILE: &str = "key-entry-draft.json";

/// Why a key-entry call did nothing, or gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEntryRefused {
    /// Signed out, locked, or the session moved since the call (or its proof) began.
    NotOpen,
    /// The typed words are not this account's.
    WordsDoNotMatch,
    /// The server takes this write only with a plan.
    NeedsAPlan,
    Offline,
    /// Another client kept writing: try again.
    Busy,
    Failed,
}

fn refused(error: AccountError) -> KeyEntryRefused {
    match error.code() {
        "words_do_not_match" => KeyEntryRefused::WordsDoNotMatch,
        "pass_not_enabled" => KeyEntryRefused::NeedsAPlan,
        "offline" => KeyEntryRefused::Offline,
        "busy" => KeyEntryRefused::Busy,
        _ => KeyEntryRefused::Failed,
    }
}

/// The person proved themself for one showing of the words. Not copyable: [`Engine::key_entry_reveal`] takes it.
pub struct RevealProof {
    turn: SessionGeneration,
}

impl std::fmt::Debug for RevealProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RevealProof")
    }
}

/// Core's transport for one session: a request leaves only while that session's token is the one in memory, and,
/// for a person's call, while the session has not moved (a screen lock moves it).
struct Http {
    client: reqwest::Client,
    base: String,
    token: Zeroizing<String>,
    acct: Arc<AccountRuntime>,
    turn: Option<SessionGeneration>,
}

impl Http {
    fn session_holds(&self) -> bool {
        let same = self
            .acct
            .session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|session| session.token == *self.token);
        same && self.turn.is_none_or(|turn| self.acct.session_unchanged_since(turn))
    }
}

impl AccountHttp for Http {
    async fn request(&self, method: &str, path: &str, body: Option<String>) -> Result<(u16, String), AccountError> {
        let gone = || AccountError::Network(String::new());
        if !self.session_holds() {
            return Err(gone());
        }
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| gone())?;
        let mut request = self
            .client
            .request(method, format!("{}/api{path}", self.base))
            .bearer_auth(self.token.as_str());
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let response = request.send().await.map_err(|_| gone())?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(|_| gone())?;
        Ok((status, text))
    }

    /// The token is fixed for the life of this transport.
    fn set_session_token(&self, _token: Option<&str>) {}
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

/// Written whole or not at all, readable by this person only (the temporary file's own mode).
fn write_draft(file: &Path, draft: &KeyEntryDraft) -> std::io::Result<()> {
    let folder = file.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(folder)?;
    let mut temporary = tempfile::NamedTempFile::new_in(folder)?;
    temporary.write_all(&draft.to_bytes())?;
    temporary.persist(file).map_err(|error| error.error)?;
    Ok(())
}

/// Sends the waiting draft. A clone shares the one-send-at-a-time mark, so the engine and its host wrapper (the
/// network coming back) never send side by side.
#[derive(Clone)]
pub(super) struct DraftSender {
    acct: Arc<AccountRuntime>,
    client: reqwest::Client,
    base: String,
    file: PathBuf,
    sending: Arc<AtomicBool>,
}

impl DraftSender {
    pub(super) fn new(acct: Arc<AccountRuntime>, client: reqwest::Client, base: String, state_dir: &Path) -> Self {
        Self {
            acct,
            client,
            base,
            file: state_dir.join(DRAFT_FILE),
            sending: Arc::default(),
        }
    }

    pub(super) fn drop_draft(&self) {
        if let Err(error) = std::fs::remove_file(&self.file)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("key entry: the waiting draft was not removed");
        }
    }

    /// Keep the draft of the account just made, then send it in the background.
    pub(super) fn keep_and_send(&self, draft: KeyEntryDraft, runtime: &tokio::runtime::Handle) {
        if write_draft(&self.file, &draft).is_err() {
            tracing::warn!("key entry: the draft could not be kept on this computer");
        }
        self.send_in_background(Some(draft), runtime);
    }

    /// Send what waits, if anything does and a key is in memory.
    pub(super) fn send_waiting(&self, runtime: &tokio::runtime::Handle) {
        if self.file.exists() {
            self.send_in_background(None, runtime);
        }
    }

    fn send_in_background(&self, draft: Option<KeyEntryDraft>, runtime: &tokio::runtime::Handle) {
        if self.sending.swap(true, Ordering::SeqCst) {
            return;
        }
        let sender = self.clone();
        runtime.spawn(async move {
            sender.send(draft).await;
            sender.sending.store(false, Ordering::SeqCst);
        });
    }

    async fn send(&self, draft: Option<KeyEntryDraft>) {
        if self.acct.auth_health.is_expired() {
            return;
        }
        // Work, not a person's call: a locked screen does not stop it; a closed vault has no session.
        let Some((token, master)) = self
            .acct
            .session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|session| {
                (
                    Zeroizing::new(session.token.clone()),
                    MasterKey::from_bytes(session.master_key),
                )
            })
        else {
            return;
        };
        let draft = match draft {
            Some(draft) => draft,
            None => {
                let Ok(bytes) = std::fs::read(&self.file) else {
                    return;
                };
                let Ok(draft) = KeyEntryDraft::from_bytes(&bytes) else {
                    self.drop_draft();
                    return;
                };
                draft
            }
        };
        // Sealed under another account's key: the account changed, and the draft goes.
        let Ok(root) = derive_product_key(&master, Product::Pass) else {
            return;
        };
        if unwrap_vault_key(&root, &draft.vault_id, &draft.wrapped_key).is_err() {
            self.drop_draft();
            return;
        }
        let http = Http {
            client: self.client.clone(),
            base: self.base.clone(),
            token,
            acct: self.acct.clone(),
            turn: None,
        };
        match key_entry::store_draft(&http, &master, &draft, now_ms()).await {
            // `NotStored`: the entry was deleted on purpose, so the draft is never wanted again.
            Ok(KeyEntryStatus::Stored | KeyEntryStatus::NotStored) => self.drop_draft(),
            Ok(KeyEntryStatus::Hidden) => {}
            Err(error) => tracing::info!(code = error.code(), "key entry: the draft waits"),
        }
    }
}

impl<C: CredentialStores> Engine<C> {
    /// Whether the account's words are stored.
    pub fn key_entry_status(&self) -> Result<KeyEntryStatus, KeyEntryRefused> {
        let (http, master, _) = self.key_entry_session(None)?;
        self.runtime
            .block_on(key_entry::status(&http, &master, now_ms()))
            .map_err(refused)
    }

    /// Store the typed words. Core proves them against the account's key before any request.
    pub fn key_entry_add(&self, words: Zeroizing<String>) -> Result<KeyEntryStatus, KeyEntryRefused> {
        let (http, master, email) = self.key_entry_session(None)?;
        let user_id = self
            .session_user_id
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .or_else(|| self.vault().session_owner().ok().flatten())
            .ok_or(KeyEntryRefused::Failed)?;
        let account = KeyEntryAccount {
            email: &email,
            api_base: &self.config.api_base,
            user_id: &user_id,
            now_ms: now_ms(),
        };
        let status = self
            .runtime
            .block_on(key_entry::store_words(&http, &master, &words, &account))
            .map_err(refused)?;
        if status == KeyEntryStatus::Stored {
            self.key_entry.drop_draft();
        }
        Ok(status)
    }

    /// A proof from the account password, confirmed online and counted ([`Engine::confirm_password_online`]).
    pub fn key_entry_confirm_password(&self, password: Zeroizing<String>) -> Result<RevealProof, StartSettingRefused> {
        let turn = self.acct.session_generation();
        self.confirm_password_online(password)?;
        if !self.acct.session_unchanged_since(turn) {
            return Err(StartSettingRefused::NotOpen);
        }
        Ok(RevealProof { turn })
    }

    /// A proof from the host's statement that Touch ID or Windows Hello verified the person. `asked_at` is
    /// [`Engine::session_turn`] as read when the prompt was asked for. A cancelled or failed prompt calls nothing.
    pub fn key_entry_device_verified(&self, asked_at: SessionGeneration) -> Result<RevealProof, KeyEntryRefused> {
        if self.lock_state() != LockState::Open || !self.acct.session_unchanged_since(asked_at) {
            return Err(KeyEntryRefused::NotOpen);
        }
        Ok(RevealProof { turn: asked_at })
    }

    /// The twelve words, or `None` when none are stored or travel mode hides them. An answer that arrives after a
    /// lock, sign-out or account change is dropped.
    pub fn key_entry_reveal(&self, proof: RevealProof) -> Result<Option<Zeroizing<String>>, KeyEntryRefused> {
        let (http, master, _) = self.key_entry_session(Some(proof.turn))?;
        let words = self.runtime.block_on(key_entry::reveal(&http, &master));
        self.acct
            .while_session_is(&self.writes, proof.turn, move |_| words.map_err(refused))
            .unwrap_or(Err(KeyEntryRefused::NotOpen))
    }

    /// The transport, the key and the email of the open session; with `proven_at`, only of that very turn.
    fn key_entry_session(
        &self,
        proven_at: Option<SessionGeneration>,
    ) -> Result<(Http, MasterKey, String), KeyEntryRefused> {
        let (token, master, email, turn) = self
            .person_session(|session, turn| {
                (
                    Zeroizing::new(session.token.clone()),
                    MasterKey::from_bytes(session.master_key),
                    session.email.clone().unwrap_or_default(),
                    turn,
                )
            })
            .map_err(|_| KeyEntryRefused::NotOpen)?;
        if proven_at.is_some_and(|proven| proven != turn) {
            return Err(KeyEntryRefused::NotOpen);
        }
        let http = Http {
            client: self.client.clone(),
            base: self.config.api_base.clone(),
            token,
            acct: self.acct.clone(),
            turn: Some(turn),
        };
        Ok((http, master, email))
    }
}
