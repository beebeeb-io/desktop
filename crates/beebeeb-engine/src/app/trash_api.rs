//! The account's Trash, for a host without a UI toolkit (the native Trash window): every item in it, with its name
//! decrypted here, in the engine, with the session's vault key, from the server, bound to the session that asked. Only
//! the place an item was in comes from this computer, and only when its data is this account's. Moved from
//! the Tauri shell's `desktop_trash_list` (`src-tauri/src/account_commands.rs`) so the native app needs
//! no shell code for it; the Tauri command went with that shell.
//!
//! [`Engine::restore_items_for`] puts items back and [`Engine::trash_items_for`] moves items to Trash, each bound to
//! the session of the press (nothing is sent under another). There is no unbound form of either.
//!
//! [`Engine::trash_listing`] BLOCKS on the handle's runtime, as every method of the handle does: call it from a worker
//! thread, never from the UI thread. A failure is an [`AccountCallError`] (fixed words, never a server's body).
//!
//! Must not: log a name, an id or anything the server sends; hand the vault key to anything but the name decryption
//! (the API client of the call gets none: listing the Trash decrypts nothing on the wire).

use std::collections::{HashMap, HashSet};

use zeroize::Zeroizing;

use super::settings_api::{kind_of, AccountCallError};
use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::account_dto::DesktopTrashItem;
use crate::api_client::{AccountRefused, ApiClient, ProtectedFolderRefused, SealedFor};
use crate::owner_keys;

/// The account's Trash as the server listed it, and the session it was listed for.
#[derive(Clone)]
pub struct TrashListing {
    /// The session the listing belongs to: a host compares it with [`Engine::session_turn`] and drops a listing
    /// whose session is gone (a lock, a sign-out, another account's sign-in), before it draws a name of it.
    pub session: SessionGeneration,
    pub items: Vec<DesktopTrashItem>,
}

/// Why an item was not moved to Trash ([`Engine::trash_items_for`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotTrashed {
    /// It is refused for what the item is (the Backups folder): asking again changes nothing.
    Protected,
    /// Somebody else shared this item itself, and only they can delete it. Asking again changes nothing.
    SomebodyElses,
    /// An item in a folder somebody else shared, whose delete could not be taken back: nothing is sent before the person
    /// agreed ([`Engine::agree_to_shared_deletes`]).
    AskFirst,
    /// An item in a folder somebody else shared, and the server refused it. Asking again changes nothing.
    Refused,
    /// The call failed, by its kind. `NotSignedIn`: the session of the press is gone, and nothing was sent.
    Call(AccountCallError),
}

/// Why an item was not put back from Trash ([`Engine::undo_trash_for`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotPutBack {
    /// Its delete was sent, and it is in the Trash of who shared it: only they can put it back.
    OwnersTrash,
    /// This account cannot put it back, and it is not known to be in its owner's Trash. Asking again changes nothing.
    ForGood,
    /// The call failed, by its kind.
    Call(AccountCallError),
}

/// How the delete of an item of somebody else's left the app.
#[derive(Clone, Copy)]
enum SharedTrash {
    /// Queued, by a press at this time (unix seconds).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Queued(i64),
    /// Sent at the press, and the server took it.
    Sent,
}

/// The deletes of somebody else's items made in the app, by item, with the session of the press. Kept beside the item's
/// row, which goes soon after its delete is sent.
#[derive(Default)]
pub(super) struct SharedTrashes {
    made: std::sync::Mutex<std::collections::HashMap<String, (SessionGeneration, SharedTrash)>>,
    /// The session in which the person agreed that such a delete is for everybody. Asked again in the next one.
    agreed: std::sync::Mutex<Option<SessionGeneration>>,
}

impl SharedTrashes {
    fn note(&self, session: SessionGeneration, id: &str, trash: SharedTrash) {
        let mut trashes = self.made.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        trashes.retain(|_, (made_in, _)| *made_in == session);
        trashes.insert(id.to_string(), (session, trash));
    }

    fn of(&self, session: SessionGeneration, id: &str) -> Option<SharedTrash> {
        let trashes = self.made.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        trashes.get(id).filter(|(made_in, _)| *made_in == session).map(|(_, trash)| *trash)
    }

    fn agree(&self, session: SessionGeneration) {
        *self.agreed.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session);
    }

    fn agreed(&self, session: SessionGeneration) -> bool {
        *self.agreed.lock().unwrap_or_else(std::sync::PoisonError::into_inner) == Some(session)
    }
}

/// How many items, never one of them: a listing holds decrypted names, and a `{:?}` must not print one.
impl std::fmt::Debug for TrashListing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrashListing")
            .field("session", &self.session)
            .field("items", &self.items.len())
            .finish()
    }
}

#[cfg(test)]
#[path = "trash_api_tests.rs"]
mod local_mark_tests;

impl<C: CredentialStores> Engine<C> {
    /// Every item in the account's Trash (`GET /api/v1/files?trashed=true`, every page), from the server, for the
    /// session in memory, each name decrypted with that session's vault key. Only the place of an item (its folder,
    /// and that folder's name) comes from this computer, and only when its data is this account's. A name
    /// that cannot be decrypted is never guessed from a server field: it reads "Encrypted item <id>…" (a shared
    /// item's: `blocked_name`).
    ///
    /// No session in memory (signed out, or locked): [`AccountCallError::NotSignedIn`], and nothing is asked. A
    /// session that changed while the call ran (a lock, a sign-out, another sign-in): `NotSignedIn` too, and the
    /// answer is dropped here, never handed over.
    pub fn trash_listing(&self) -> Result<TrashListing, AccountCallError> {
        self.trash_listing_with(|_| {})
    }

    /// [`Engine::trash_listing`], and its first page as soon as that is here, when more pages follow: `first` is called
    /// at most once, on the calling thread, and only while the session is the one that asked. What it hands over is
    /// part of the Trash: a folder's size is that of the files seen so far.
    pub fn trash_listing_with(&self, first: impl FnOnce(TrashListing)) -> Result<TrashListing, AccountCallError> {
        // The token, the key and the session's generation leave the session's lock together, as copies of their own,
        // wiped when this call ends (the token inside the call's client, which wipes it on drop; the key in a
        // `Zeroizing`).
        let (token, key, session) = self
            .person_session(|current, generation| {
                (current.token.clone(), Zeroizing::new(current.master_key), generation)
            })
            .map_err(|_| AccountCallError::NotSignedIn)?;
        let api = ApiClient::new(self.config.api_base.clone(), token, [0; 32]);
        // Each page is decrypted as it comes; its JSON goes with it.
        let mut items: Vec<DesktopTrashItem> = Vec::new();
        let mut first = Some(first);
        self.runtime
            .block_on(api.trashed_pages(|page, more| {
                items.extend(page.iter().filter_map(|meta| trash_item_from_meta(meta, &key)));
                if more && let Some(first) = first.take() {
                    let mut part = items.clone();
                    self.fill_places_from_here(&mut part, session);
                    if self.session_is_still(session, &key) {
                        first(TrashListing {
                            session,
                            items: trash_roots(part),
                        });
                    }
                }
            }))
            .map_err(|error| kind_of(&error))?;
        drop(api);
        if !self.acct.session_unchanged_since(session) {
            return Err(AccountCallError::NotSignedIn);
        }
        self.fill_places_from_here(&mut items, session);
        let items = trash_roots(items);
        // The hand-over: only while the session in memory is the one the token and the key were copied from, asked
        // with no session change half done. A listing made for a session that is ending is dropped here.
        if !self.session_is_still(session, &key) {
            return Err(AccountCallError::NotSignedIn);
        }
        Ok(TrashListing { session, items })
    }

    /// [`fill_places`] from this computer's rows, only while they are `session`'s own ([`Engine::local_state`] proves
    /// it, before and after the read). Refused, another session's or changed meanwhile: `items` stay as they came.
    fn fill_places_from_here(&self, items: &mut Vec<DesktopTrashItem>, session: SessionGeneration) {
        let Ok(state) = self.local_state() else {
            return;
        };
        if state.session() != session {
            return;
        }
        let mut placed = items.clone();
        let read = state.with(|db| {
            fill_places(&mut placed, &|id| {
                db.get_file(id).ok().flatten().map(|row| (row.parent_id, row.path))
            });
        });
        if read.is_ok() {
            *items = placed;
        }
    }

    /// How many items are in the account's Trash (`GET /api/v1/files/count`, the server's own count), for the session
    /// `session` names and no other: the token is copied only while that session is still the one in memory, and
    /// nothing is sent otherwise ([`AccountCallError::NotSignedIn`]). Reads nothing locally and decrypts nothing: the
    /// sidebar's badge, which must not read the whole Trash. BLOCKS on the handle's runtime: call it from a worker.
    pub fn trash_count_for(&self, session: SessionGeneration) -> Result<u64, AccountCallError> {
        self.account_call_for(session, |api| async move { api.trashed_file_count().await })
    }

    /// How many moves to or from Trash this handle made (each [`Engine::trash_items_for`] or
    /// [`Engine::restore_items_for`] that moved at least one item). A window that keeps the Trash count compares it
    /// with the number it last saw: a change means the count may have moved. Never waits, sends nothing.
    pub fn trash_moves(&self) -> u64 {
        self.trash_moves.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether a person's call may be sent now: `false` behind a locked screen or a closed vault (core's answer).
    /// Never waits, sends nothing.
    pub fn person_calls_allowed(&self) -> bool {
        self.check_call(super::lock_api::Call::Person(super::lock_api::LockedAction::ViewStatus))
            .is_ok()
    }

    /// WRITES: put items back from Trash (`POST /api/v1/files/{id}/restore`, one call each, in order), for the
    /// session a person pressed under and no other. `session` is [`Engine::session_turn`] as the host read it AT
    /// THE PRESS (on its window's thread, before any worker started). Before EACH item the token is copied only
    /// while the session in memory is still that one, asked with no session change half done
    /// (`AccountRuntime::while_session_is`); a session that moved on since (a lock, a sign-out, another sign-in,
    /// even back to the same account): [`AccountCallError::NotSignedIn`], and nothing (more) is sent. Stops at the
    /// first item that fails: the ones before it are restored. The only form there is: an id chosen under one
    /// account must never be sent with another session's token.
    ///
    /// BLOCKS on the handle's runtime: call it from a worker thread.
    pub fn restore_items_for(&self, session: SessionGeneration, file_ids: &[&str]) -> Result<(), AccountCallError> {
        self.put_back(session, file_ids).map_err(|why| match why {
            NotPutBack::OwnersTrash | NotPutBack::ForGood => AccountCallError::ServerError,
            NotPutBack::Call(kind) => kind,
        })
    }

    /// WRITES: Undo of a move to Trash of `file_id` made in the app ([`Engine::trash_items_for`]), for the session of the
    /// press and no other. An own item is restored as [`Engine::restore_items_for`] does it. One in a folder somebody else
    /// shared goes to its owner's Trash, which this account cannot restore from: its delete is taken out of the queue
    /// while it still waits there (Windows). Otherwise nothing is sent, and the answer is [`NotPutBack::OwnersTrash`] when
    /// the delete is known to have reached the server.
    ///
    /// BLOCKS on the handle's runtime: call it from a worker thread.
    pub fn undo_trash_for(&self, session: SessionGeneration, file_id: &str) -> Result<(), NotPutBack> {
        let trash = self.shared_trashes.of(session, file_id);
        if trash.is_none() && !matches!(self.whose_item(file_id), SealedFor::ItsOwner) {
            return self.put_back(session, &[file_id]);
        }
        if self.session_turn() != session {
            return Err(NotPutBack::Call(AccountCallError::NotSignedIn));
        }
        if matches!(trash, Some(SharedTrash::Sent)) {
            return Err(NotPutBack::OwnersTrash);
        }
        #[cfg(target_os = "windows")]
        return self.take_back_waiting(session, file_id);
        #[cfg(not(target_os = "windows"))]
        Err(NotPutBack::ForGood)
    }

    /// Whether [`Engine::undo_trash_for`] can still bring `file_id` back, which was moved to Trash in the app: an own item,
    /// or on Windows one somebody else shared whose delete waits in the queue. This PC's local state alone, sends nothing.
    pub fn undo_reaches(&self, file_id: &str) -> bool {
        match self.shared_trashes.of(self.session_turn(), file_id) {
            Some(SharedTrash::Sent) => return false,
            None if !matches!(self.whose_item(file_id), SealedFor::ItsOwner) => return true,
            _ => {}
        }
        #[cfg(target_os = "windows")]
        return self.local_state().is_ok_and(|state| {
            state.with(|db| matches!(db.rows_of_unsent_trash(file_id), Ok(Some(_)))).unwrap_or(false)
        });
        #[cfg(not(target_os = "windows"))]
        false
    }

    fn put_back(&self, session: SessionGeneration, file_ids: &[&str]) -> Result<(), NotPutBack> {
        let mut restored = false;
        // Whether the account's list has to say what came back.
        let mut asks_the_list = false;
        let mut outcome = Ok(());
        #[cfg(target_os = "macos")]
        let mut put_back: Vec<String> = Vec::new();
        for id in file_ids {
            let id_str = *id;
            let id = id.to_string();
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            let kept_id = id.clone();
            let sent = self.account_call_for(session, move |api| async move {
                match api.restore_file_sent(&id).await {
                    Ok(()) => Ok(true),
                    Err(error) if is_not_found(&error) => Ok(false),
                    Err(error) => Err(error),
                }
            });
            outcome = match sent {
                Ok(true) => Ok(()),
                Ok(false) => Err(NotPutBack::ForGood),
                Err(kind) => Err(NotPutBack::Call(kind)),
            };
            if outcome.is_err() {
                break;
            }
            restored = true;
            asks_the_list |= !self.holds_file(id_str);
            // Fix-all 2, item 12 (a Mac): the row is out of the trash view now, as the server's restore op does it
            // (`apply_sync_op`: `file_restore`), so the list and Finder show the item back at once, not at the
            // re-snapshot below.
            #[cfg(target_os = "macos")]
            {
                self.mark_restored_locally(session, &kept_id);
                put_back.push(kept_id);
            }
            // 0.9.3 (Windows): the same, in the list and in Explorer.
            #[cfg(target_os = "windows")]
            self.mark_restored_locally(&kept_id);
        }
        if restored {
            self.trash_moves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        // Ask the sync engine to take the server's list again (the signed-in account's local state only; asks nothing of
        // a state that is not the session's), also when a later item failed. Not for a file whose row is here: it is live
        // again as it was.
        if asks_the_list {
            self.request_resnapshot();
        }
        #[cfg(target_os = "macos")]
        self.tell_finder_of_the_trash(put_back);
        outcome
    }

    /// WRITES: move items to Trash (`DELETE /api/v1/files/{id}`, one call each, in order; never the permanent
    /// delete, never a confirm token), for the session a person pressed under and no other. `session` is
    /// [`Engine::session_turn`] as the host read it AT THE PRESS; the rule is [`Engine::restore_items_for`]'s:
    /// before EACH item the token is copied only while the session in memory is still that one, and a session that
    /// moved on since is [`AccountCallError::NotSignedIn`] with nothing (more) sent. Stops at the first item that
    /// fails: the ones before it are in Trash. Any 2xx is a trash that was made: the body is not read.
    ///
    /// 0.9.4 (Windows): an item in a folder somebody else shared is queued instead, while sync runs, and waits as a
    /// delete in File Explorer does, so that Undo can take it back ([`Engine::undo_trash_for`]). 0.9.5: one that is not
    /// queued cannot be taken back, so the first of a session is refused with [`NotTrashed::AskFirst`].
    ///
    /// BLOCKS on the handle's runtime: call it from a worker thread.
    pub fn trash_items_for(&self, session: SessionGeneration, file_ids: &[&str]) -> Result<(), NotTrashed> {
        let mut trashed = false;
        // Whether the account's list has to say what went.
        let mut asks_the_list = false;
        let mut outcome = Ok(());
        #[cfg(target_os = "macos")]
        let mut moved: Vec<String> = Vec::new();
        for id in file_ids {
            // Its owner's to delete: nothing is sent.
            if self.is_share_root(id) {
                outcome = Err(NotTrashed::SomebodyElses);
                break;
            }
            let id_str = *id;
            let id = id.to_string();
            let whose = self.whose_item(id_str);
            #[cfg(target_os = "windows")]
            if matches!(whose, SealedFor::ItsOwner) && self.queue_shared_trash(session, id_str) {
                continue;
            }
            if matches!(whose, SealedFor::ItsOwner) && !self.shared_trashes.agreed(session) {
                outcome = Err(NotTrashed::AskFirst);
                break;
            }
            // The server still has something in it that was taken out here: nothing is sent until its move is.
            if self.waits_for_a_stopped_move(session, id_str) {
                outcome = Err(NotTrashed::Call(AccountCallError::Unavailable));
                break;
            }
            let sent = self.account_call_for(session, move |api| async move {
                match api.trash_file_sent(&id, whose).await {
                    Ok(()) => Ok(None),
                    Err(error) if error.chain().any(|cause| cause.is::<ProtectedFolderRefused>()) => {
                        Ok(Some(NotTrashed::Protected))
                    }
                    Err(error)
                        if matches!(whose, SealedFor::ItsOwner)
                            && crate::engine_bridge::error_http_status(&error) == Some(403)
                            && !error.chain().any(|cause| cause.is::<AccountRefused>()) =>
                    {
                        Ok(Some(NotTrashed::Refused))
                    }
                    Err(error) => Err(error),
                }
            });
            outcome = match sent {
                Ok(None) => {
                    if matches!(whose, SealedFor::ItsOwner) {
                        self.shared_trashes.note(session, id_str, SharedTrash::Sent);
                        asks_the_list = true;
                    }
                    self.mark_trashed_locally(id_str);
                    #[cfg(target_os = "macos")]
                    moved.push(id_str.to_string());
                    Ok(())
                }
                Ok(Some(refused)) => Err(refused),
                Err(kind) => Err(NotTrashed::Call(kind)),
            };
            if outcome.is_err() {
                break;
            }
            trashed = true;
        }
        if trashed {
            self.trash_moves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        // An own item is marked here, and the account's changes name each item that went, as for a trash made elsewhere: the
        // whole list, which leaves trashed rows alone, adds nothing. They do not name one that somebody else shared.
        if asks_the_list {
            self.request_resnapshot();
        }
        #[cfg(target_os = "macos")]
        self.tell_finder_of_the_trash(moved);
        outcome
    }

    /// The person agreed that a delete in a folder somebody else shared is for everybody: in this session
    /// [`Engine::trash_items_for`] no longer answers [`NotTrashed::AskFirst`]. Never waits, sends nothing.
    pub fn agree_to_shared_deletes(&self) {
        self.shared_trashes.agree(self.session_turn());
    }

    /// Before a delete of the folder `id` is checked: what was moved out of it and waits for something that does not come
    /// by itself (a new file there is no room for) is set right, as a delete in the queue does. A move that is on its way
    /// is not touched, and `file_ops::check_trashable` still refuses the folder for it. Best effort, sends nothing.
    pub fn settle_moves_out_of(&self, session: SessionGeneration, id: &str) {
        let Ok(state) = self.local_state_for_changes() else {
            return;
        };
        if state.session() != session {
            return;
        }
        if let Ok(Err(error)) = state.with(|db| db.settle_waiting_moves_out_of(id)) {
            tracing::warn!(%error, "the moves out of a folder could not be looked at before it is deleted");
        }
    }

    /// Whether a save that stopped moved its file out of the folder `id`, and the server has not heard of that. The move
    /// is sent by itself then, so the same press works once it landed. Best effort without a local state, as a trash.
    fn waits_for_a_stopped_move(&self, session: SessionGeneration, id: &str) -> bool {
        let stopped = self.local_state().and_then(|state| state.with(|db| db.has_stopped_move_out_of(id)));
        if !matches!(stopped, Ok(Ok(true))) {
            return false;
        }
        let Ok(state) = self.local_state_for_changes() else {
            return true;
        };
        if state.session() != session {
            return true;
        }
        match state.with(|db| db.send_stopped_moves_out_of(id)) {
            Ok(Ok(waits)) => waits,
            Ok(Err(error)) => {
                tracing::warn!(%error, "the move of a stopped save could not be sent before its old folder is deleted");
                true
            }
            Err(_) => true,
        }
    }

    /// The delete of `id`, somebody else's item, waits in the queue now, under the session of the press. `false`: it does
    /// not (sync is off, or its entry has to stay), the item is live, and it is sent at once as an own item's is.
    #[cfg(target_os = "windows")]
    fn queue_shared_trash(&self, session: SessionGeneration, id: &str) -> bool {
        if !self.is_syncing() {
            return false;
        }
        let (Ok(state), Ok(root)) = (self.local_state_for_changes(), self.sync_root()) else {
            return false;
        };
        let Ok((token, key)) = self.edit_credentials(session) else {
            return false;
        };
        if state.session() != session {
            return false;
        }
        let pressed_at = super::uploads_api::unix_now();
        let queued = state.with_shared(|db| {
            let api = std::sync::Arc::new(ApiClient::new(self.config.api_base.clone(), token, *key));
            crate::engine_bridge::EngineBridge::new(self.identity, db, api).queue_trash_that_waits(&root, id)
        });
        match queued {
            Ok(Ok(queued)) => {
                if queued {
                    self.shared_trashes.note(session, id, SharedTrash::Queued(pressed_at));
                }
                queued
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "a delete in the app of a shared item could not be queued");
                false
            }
            // The session ended meanwhile: the call below says so, and sends nothing.
            Err(_) => false,
        }
    }

    /// One press moves many items to Trash, each with a call of its own ([`Engine::trash_items_for`]). The deletes of
    /// `file_ids` that wait in the queue wait on while there are `more` items to go, and their usual time from now after
    /// the last: the person can undo none of them before that. Sends nothing; not Windows: nothing waits.
    #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
    pub fn trashes_of_a_press_wait(&self, session: SessionGeneration, file_ids: &[&str], more: bool) {
        #[cfg(target_os = "windows")]
        if let Ok(state) = self.local_state_for_changes()
            && state.session() == session
            && let Ok(Err(error)) = state.with(|db| crate::engine_bridge::trashes_wait(db, file_ids, more))
        {
            tracing::warn!(%error, "the wait of more than one delete in the app could not be set");
        }
    }

    /// Takes the delete of `id`, somebody else's item, out of the queue: it is live again. [`NotPutBack::OwnersTrash`]:
    /// the server took it. [`NotPutBack::ForGood`]: it is not in the queue as it was, and nothing says that it was sent.
    #[cfg(target_os = "windows")]
    fn take_back_waiting(&self, session: SessionGeneration, id: &str) -> Result<(), NotPutBack> {
        // Nothing was written, and asking again may do it: also while the delete is being tried, perhaps without a
        // connection.
        let not_now = NotPutBack::Call(AccountCallError::ServerError);
        let state = self.local_state_for_changes().map_err(|_| not_now)?;
        if state.session() != session {
            return Err(NotPutBack::Call(AccountCallError::NotSignedIn));
        }
        match state.with(|db| crate::engine_bridge::take_back_waiting_trash(db, id)) {
            Ok(Ok(Some(true))) => {
                // The runner makes its entry again.
                self.nudge_runner();
                Ok(())
            }
            Ok(Ok(Some(false))) => {
                let accepted = match self.shared_trashes.of(session, id) {
                    Some(SharedTrash::Queued(at)) => {
                        matches!(state.with(|db| db.trash_was_accepted_since(id, at)), Ok(Ok(true)))
                    }
                    Some(SharedTrash::Sent) => true,
                    None => false,
                };
                Err(if accepted { NotPutBack::OwnersTrash } else { NotPutBack::ForGood })
            }
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => Err(not_now),
        }
    }

    /// Whose item a trash of `id` says it is: somebody else's when this account's local state has it from a share.
    fn whose_item(&self, id: &str) -> SealedFor {
        let shared = self.local_state().is_ok_and(|state| {
            state.with(|db| {
                db.get_file_contract_state(id)
                    .is_ok_and(|item| item.is_some_and(|item| item.is_shared()))
            })
            .unwrap_or(false)
        });
        if shared { SealedFor::ItsOwner } else { SealedFor::ThisAccount }
    }

    /// After the server accepted a trash: park the item (and a folder's subtree) `Trashing` in this account's
    /// local state, so the Files view (which reads it) drops it now instead of waiting for a re-snapshot, and the
    /// snapshot's `Trashing` guard keeps it from coming back. 0.9.3 (Windows): the item goes from the sync folder too,
    /// here: the server's own word of this trash finds the rows marked already and removes nothing. Best effort: no
    /// local state, no row: nothing.
    fn mark_trashed_locally(&self, id: &str) {
        let root = self.sync_root();
        if let Ok(state) = self.local_state_for_changes() {
            let _ = state.with(|db| db.forget_refused_delete(id));
            let _ = state.with(|db| match &root {
                Ok(root) => crate::engine_bridge::trash_in_place(db, root, id),
                Err(_) => {
                    let _ = db.mark_subtree_trashing(id);
                }
            });
        }
    }

    /// Whether this account's local state has a row of the file `id`. Not of a folder: something in it may have been
    /// deleted on its own.
    fn holds_file(&self, id: &str) -> bool {
        self.local_state()
            .and_then(|state| state.with(|db| matches!(db.get_file(id), Ok(Some(row)) if !row.is_dir())))
            .unwrap_or(false)
    }

    /// Whether this account's local state has `id` as what somebody shared itself: a folder, or a single file.
    fn is_share_root(&self, id: &str) -> bool {
        let read = self
            .local_state()
            .and_then(|state| state.with(|db| db.get_file_contract_state(id)));
        matches!(read, Ok(Ok(Some(item))) if item.is_share_root())
    }

    /// 0.9.3 (Windows): after the server accepted a restore, the item is live in this account's local state at once, at
    /// the place the server gave it; the placeholder pass brings it back in Explorer. Without it the row stayed in the
    /// Trash here for good: the list a restore asks for leaves such rows alone. Best effort, as a trash.
    #[cfg(target_os = "windows")]
    fn mark_restored_locally(&self, id: &str) {
        let root = self.sync_root();
        if let Ok(state) = self.local_state_for_changes() {
            let _ = state.with(|db| match &root {
                Ok(root) => crate::engine_bridge::restore_in_place(db, root, id),
                Err(_) => {
                    let _ = db.untrash_restored(id);
                }
            });
        }
    }

    /// Fix-all 2, item 12 (a Mac): after the server accepted a restore, the item (and a folder's subtree) is out of the
    /// trash view in this account's local state at once, as the server's `file_restore` op does it when the row is held
    /// `Trashing`: the window shows it back and the working-set log has the change. 0.9.5: only what the server restored;
    /// what was deleted on its own in a folder stays in the Trash. Best effort: no local state, no row: nothing (the
    /// re-snapshot a restore asks for settles it).
    #[cfg(target_os = "macos")]
    fn mark_restored_locally(&self, session: SessionGeneration, id: &str) {
        let still_trashed = self.still_trashed(session, id);
        if let Ok(state) = self.local_state_for_changes() {
            let _ = state.with(|db| db.untrash_what_came_back(id, &still_trashed));
        }
    }

    /// What the account's Trash lists after `id` was restored, when `id` is a folder of which it is not known here what
    /// in it was deleted on its own; else nothing. Best effort: a list that cannot be read is an empty one.
    #[cfg(target_os = "macos")]
    fn still_trashed(&self, session: SessionGeneration, id: &str) -> std::collections::HashSet<String> {
        let asks = self
            .local_state()
            .and_then(|state| {
                state.with(|db| {
                    matches!(db.get_file(id), Ok(Some(row)) if row.is_dir())
                        && matches!(db.has_trash_undo(id), Ok(false))
                })
            })
            .unwrap_or(false);
        if !asks {
            return std::collections::HashSet::new();
        }
        match self.account_call_for(session, |api| async move { api.list_trashed_files_all().await }) {
            Ok(listed) => crate::state_db::ids_of_listed(&listed),
            Err(_) => {
                tracing::warn!("what stays in the Trash of a restored folder could not be read");
                std::collections::HashSet::new()
            }
        }
    }

    /// Fix-all 2, item 12 (a Mac): Finder is told at once that `ids` went to the trash or came back: the folder each lives
    /// in (its listing shows it, or no longer does) and the trash.
    #[cfg(target_os = "macos")]
    fn tell_finder_of_the_trash(&self, ids: Vec<String>) {
        use crate::file_provider_port::{Container, FinderTell, containers_of, tell_finder};
        if ids.is_empty() {
            return;
        }
        let mut containers = self
            .local_state_for_changes()
            .ok()
            // Where each item lives (a trash moves no row, so the log holds no move of this edit: read none of it).
            .and_then(|state| state.with(|db| containers_of(db, &ids, i64::MAX)).ok())
            .unwrap_or_default();
        if !containers.contains(&Container::Trash) {
            containers.push(Container::Trash);
        }
        tell_finder(FinderTell {
            working_set: true,
            ids,
            containers,
        });
    }

    /// Whether the session in memory is, now, the very one `generation` and `key` were copied from: asked with no
    /// session change half done (the session-write lock is held for the question), so an answer made for a session
    /// that a lock or a sign-out is ending is never taken for the current one. Never waits: while a session change
    /// is under way the answer is no.
    pub(super) fn session_is_still(&self, generation: SessionGeneration, key: &[u8; 32]) -> bool {
        self.acct
            .while_session_is(&self.writes, generation, |session| {
                // Every byte is compared, whatever the first difference.
                session
                    .master_key
                    .iter()
                    .zip(key.iter())
                    .fold(0u8, |differs, (a, b)| differs | (a ^ b))
                    == 0
            })
            .unwrap_or(false)
    }

    /// Test builds only: `hook` runs once, in the middle of the next lock or sign-out (the session is ending and
    /// not yet gone from memory), on the thread that locks.
    #[cfg(any(test, feature = "test-support"))]
    pub fn during_next_forget_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *self.forget_hook_for_test.lock().unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    /// The session's generation now: it moves on at every sign-in, unlock, lock and sign-out. In memory, never
    /// waits: a window may ask on every frame.
    pub fn session_turn(&self) -> SessionGeneration {
        self.acct.session_generation()
    }

    /// Whether a session is in memory (signed in and unlocked). Never waits on the network or a credential store.
    pub fn has_session(&self) -> bool {
        self.unlocked()
    }

    /// How far the listing of the account's files has come while a snapshot is being ingested (`(listed, total)`):
    /// `None` when none is, or when the host keeps no transfer board. In memory, never waits.
    pub fn first_listing(&self) -> Option<(u64, u64)> {
        self.host.transfer_board()?.first_listing()
    }

    /// w31: where the account's first file list on this PC is, as the running engine last said it; `Here` when the
    /// host keeps no transfer board. In memory, never waits: a window asks on every frame.
    pub fn first_list(&self) -> crate::transfer_progress::FirstList {
        self.host
            .transfer_board()
            .map(|board| board.first_list())
            .unwrap_or_default()
    }

    /// w31: Try again on a first file list that failed: the running engine pulls now. Never waits; no engine: nothing.
    /// Fix-all 2 (04-first-sync): it is a person's ask, so the wait a failed first list left is lifted first: one press,
    /// one request to the server (`first_list_retry::on_tick_wake`). The Files window's banner, Photos' empty state and
    /// the menu bar's Try again all come here.
    pub fn retry_first_list(&self) {
        if let Some(board) = self.host.transfer_board() {
            board.ask_retry_now();
        }
    }

    /// Wake the host's loop, as the engine does when its own view changed: for a host's worker that has an answer
    /// for the window. Nothing is queued.
    pub fn wake_host(&self) {
        self.host.wake();
    }
}

/// Whether the server answered that there is no such item for this account.
fn is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .and_then(reqwest::Error::status)
            .is_some_and(|status| status == reqwest::StatusCode::NOT_FOUND)
    })
}

/// What this computer's row of an item says of its place: its folder's id and its own path.
pub type RowPlace = (Option<String>, String);

/// Where each item was, by what this computer knows. `row_of`: the place an item's row here gives, if it has a row.
/// The folder the server sent stays; without one it is the row's. An empty id is no folder. Each folder is read once.
pub fn fill_places(items: &mut [DesktopTrashItem], row_of: &dyn Fn(&str) -> Option<RowPlace>) {
    let mut folder_names: HashMap<String, Option<String>> = HashMap::new();
    for item in items {
        let row = row_of(&item.id);
        let known_here = row.is_some();
        let is_id = |id: &String| !id.is_empty();
        item.parent_id = item
            .parent_id
            .take()
            .filter(is_id)
            .or_else(|| row.and_then(|(parent, _)| parent).filter(is_id));
        item.was_in = match &item.parent_id {
            Some(folder) => folder_names
                .entry(folder.clone())
                .or_insert_with(|| row_of(folder).and_then(|(_, path)| last_part(&path)))
                .clone(),
            None => known_here.then(|| "Files".to_string()),
        };
    }
}

/// The last part of a row's path (`/docs/a` and `docs/a` both name `a`); `None` when it has none.
fn last_part(path: &str) -> Option<String> {
    path.trim_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// What a person trashed, as Trash lists it: each row once, and never a row whose parent folder is itself in Trash
/// (it went with that folder, comes back with its restore and goes with its delete for good). The server's flat
/// Trash holds every cascade-trashed row: listed as it came, a folder that holds a folder of the same name showed
/// twice (RD-d2). A row whose parent is not in the listing (a live folder, the root, or a server that sends no
/// parent) is kept. Order is kept. A folder's size is that of the files it took in, so the sizes of the rows together
/// stay the size of the whole Trash.
pub fn trash_roots(items: Vec<DesktopTrashItem>) -> Vec<DesktopTrashItem> {
    let folders: HashSet<String> = items
        .iter()
        .filter(|item| item.is_folder)
        .map(|item| item.id.clone())
        .collect();
    let taken_in = sizes_taken_in(&items, &folders);
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| !item.parent_id.as_ref().is_some_and(|parent| folders.contains(parent)))
        .filter(|item| seen.insert(item.id.clone()))
        .map(|mut item| {
            if item.is_folder {
                item.size_bytes = taken_in.get(&item.id).copied().unwrap_or(0);
            }
            item
        })
        .collect()
}

/// Per outermost folder of the listing: the bytes of every file under it, each file once.
fn sizes_taken_in(items: &[DesktopTrashItem], folders: &HashSet<String>) -> HashMap<String, i64> {
    let parents: HashMap<&str, &str> = items
        .iter()
        .filter_map(|item| Some((item.id.as_str(), item.parent_id.as_deref()?)))
        .filter(|(_, parent)| folders.contains(*parent))
        .collect();
    let mut sizes: HashMap<String, i64> = HashMap::new();
    let mut seen = HashSet::new();
    for file in items.iter().filter(|item| !item.is_folder) {
        if !seen.insert(file.id.as_str()) {
            continue;
        }
        let mut top = file.id.as_str();
        // No more steps than there are links: folders that name each other end the walk too.
        for _ in 0..parents.len() {
            let Some(parent) = parents.get(top).copied() else {
                break;
            };
            top = parent;
        }
        if top != file.id {
            let size = sizes.entry(top.to_string()).or_default();
            *size = size.saturating_add(file.size_bytes.max(0));
        }
    }
    sizes
}

/// The server's row with its name decrypted (`owner_keys::display_name`), without the local state.
pub fn trash_item_from_meta(meta: &serde_json::Value, master_key: &[u8; 32]) -> Option<DesktopTrashItem> {
    let id = meta.get("id").and_then(|v| v.as_str())?.to_string();
    let name = owner_keys::display_name(meta, &id, master_key).unwrap_or_else(|| undecrypted_name(meta, &id));
    let updated_at = meta
        .get("updated_at")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
        .unwrap_or_default();
    Some(DesktopTrashItem {
        is_folder: meta
            .get("is_folder")
            .and_then(|v| v.as_bool())
            .unwrap_or_else(|| meta.get("kind").and_then(|v| v.as_str()) == Some("folder")),
        size_bytes: meta
            .get("size_bytes")
            .and_then(|v| v.as_i64())
            .or_else(|| meta.get("size").and_then(|v| v.as_i64()))
            .unwrap_or(0),
        updated_at,
        parent_id: meta.get("parent_id").and_then(|v| v.as_str()).map(str::to_string),
        was_in: None,
        id,
        name,
    })
}

/// The words for a row whose name cannot be decrypted: a shared or foreign row's `blocked_name`, else "Encrypted item"
/// and the start of its id. Unlike the Tauri shell's fallback, no plaintext field the server sends is ever shown.
pub fn undecrypted_name(meta: &serde_json::Value, id: &str) -> String {
    if !meta["acted_via_share_id"].is_null()
        || !meta["uploaded_by"].is_null()
        || !meta["owner_wrapped_file_key"].is_null()
    {
        return owner_keys::blocked_name(id);
    }
    let short = id.get(..8).unwrap_or(id);
    format!("Encrypted item {short}\u{2026}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "a0000000-0000-4000-8000-0000000000aa";

    fn key() -> [u8; 32] {
        [7; 32]
    }

    fn encrypted(id: &str, name: &str, key: &[u8; 32]) -> String {
        let master = beebeeb_core::kdf::MasterKey::from_bytes(*key);
        let file_key = beebeeb_core::kdf::derive_file_key(&master, id.as_bytes());
        beebeeb_core::encrypt::encrypt_name_for(
            &file_key,
            name,
            None,
            beebeeb_core::chunk_stream::ExpectedChunkFormat::Unrecorded,
        )
        .expect("encrypt name")
    }

    #[test]
    fn a_row_is_read_with_its_name_decrypted_with_the_vault_key() {
        let meta = json!({
            "id": ID,
            "name_encrypted": encrypted(ID, "An invented contract.pdf", &key()),
            "is_folder": false,
            "size_bytes": 1_200,
            "updated_at": "2026-11-02T10:00:00Z",
            "parent_id": "a0000000-0000-4000-8000-000000000001",
        });
        let item = trash_item_from_meta(&meta, &key()).expect("a row with an id");
        assert_eq!(item.id, ID);
        assert_eq!(item.name, "An invented contract.pdf");
        assert!(!item.is_folder);
        assert_eq!(item.size_bytes, 1_200);
        assert_eq!(item.updated_at, "2026-11-02T10:00:00Z");
        assert_eq!(item.parent_id.as_deref(), Some("a0000000-0000-4000-8000-000000000001"));
    }

    #[test]
    fn a_folder_by_kind_a_size_by_its_other_field_and_a_time_in_seconds() {
        let meta = json!({
            "id": ID,
            "name_encrypted": encrypted(ID, "Invented folder", &key()),
            "kind": "folder",
            "size": 42,
            "updated_at": 1_700_000_001,
        });
        let item = trash_item_from_meta(&meta, &key()).expect("a row with an id");
        assert!(item.is_folder);
        assert_eq!(item.size_bytes, 42);
        assert_eq!(item.updated_at, "1700000001");
        assert_eq!(item.parent_id, None);
    }

    #[test]
    fn a_name_that_does_not_decrypt_is_never_a_plaintext_field_of_the_server() {
        let meta = json!({
            "id": ID,
            "name_encrypted": encrypted(ID, "An invented secret name", &[9; 32]),
            "name": "a plaintext field",
            "display_name": "another plaintext field",
        });
        let item = trash_item_from_meta(&meta, &key()).expect("a row with an id");
        assert_eq!(item.name, "Encrypted item a0000000\u{2026}");
        assert!(!item.name.contains("secret") && !item.name.contains("plaintext"));
    }

    #[test]
    fn a_shared_row_that_does_not_decrypt_is_its_blocked_name() {
        let meta = json!({ "id": ID, "uploaded_by": "someone" });
        let item = trash_item_from_meta(&meta, &key()).expect("a row with an id");
        assert_eq!(item.name, owner_keys::blocked_name(ID));
    }

    fn listed(id: &str, name: &str, is_folder: bool, parent: Option<&str>) -> DesktopTrashItem {
        DesktopTrashItem {
            id: id.into(),
            name: name.into(),
            is_folder,
            size_bytes: 0,
            updated_at: String::new(),
            parent_id: parent.map(str::to_string),
            was_in: None,
        }
    }

    /// This computer's rows for a test: (id, folder, path).
    fn rows_here(
        rows: &'static [(&'static str, Option<&'static str>, &'static str)],
    ) -> impl Fn(&str) -> Option<(Option<String>, String)> {
        move |id| {
            rows.iter()
                .find(|(row, _, _)| *row == id)
                .map(|(_, parent, path)| (parent.map(str::to_string), path.to_string()))
        }
    }

    #[test]
    fn a_folder_of_the_list_takes_its_files_in_by_what_this_computer_knows() {
        let mut items = vec![
            listed("f", "Invented invoices", true, None),
            listed("one", "One.pdf", false, None),
            listed("two", "Two.pdf", false, None),
        ];
        items[1].size_bytes = 1_200;
        items[2].size_bytes = 800;
        fill_places(
            &mut items,
            &rows_here(&[
                ("f", None, "Invented invoices"),
                ("one", Some("f"), "Invented invoices/One.pdf"),
                ("two", Some("f"), "Invented invoices/Two.pdf"),
            ]),
        );
        let rows = trash_roots(items);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "f");
        assert_eq!(rows[0].was_in.as_deref(), Some("Files"));
        assert_eq!(rows[0].size_bytes, 2_000, "the size of the whole Trash stays the same");
    }

    #[test]
    fn where_it_was_is_the_folders_name_or_files() {
        let mut items = vec![
            listed("deep", "Deep.pdf", false, None),
            listed("top", "Top.pdf", false, None),
            listed("empty", "Empty.pdf", false, None),
            listed("unknown", "Unknown.pdf", false, None),
            listed("lost", "Lost.pdf", false, None),
        ];
        fill_places(
            &mut items,
            &rows_here(&[
                ("deep", Some("contracts"), "Documents/Contracts/Deep.pdf"),
                ("contracts", Some("documents"), "/Documents/Contracts"),
                ("top", None, "Top.pdf"),
                ("empty", Some(""), "Empty.pdf"),
                ("lost", Some("a-folder-without-a-row"), "Lost.pdf"),
            ]),
        );
        let was_in: Vec<Option<&str>> = items.iter().map(|item| item.was_in.as_deref()).collect();
        assert_eq!(was_in, [Some("Contracts"), Some("Files"), Some("Files"), None, None]);
        assert_eq!(items[2].parent_id, None, "an empty id is no folder");
    }

    #[test]
    fn the_servers_folder_wins() {
        let mut items = vec![listed("a", "Note.txt", false, Some("server"))];
        fill_places(
            &mut items,
            &rows_here(&[
                ("a", Some("here"), "Here/Note.txt"),
                ("here", None, "Here"),
                ("server", None, "Server"),
            ]),
        );
        assert_eq!(items[0].parent_id.as_deref(), Some("server"));
        assert_eq!(items[0].was_in.as_deref(), Some("Server"));
    }

    /// RD-d2: a folder trashed with a same-named folder inside it ("Film (2025)/Film (2025)/film.mkv") listed the
    /// name twice: the server's flat Trash holds every cascade-trashed row, and the view drew each one.
    #[test]
    fn what_a_trashed_folder_holds_is_listed_once_under_it_never_as_rows_of_its_own() {
        let items = vec![
            listed("f-outer", "An invented film (2025)", true, None),
            listed("f-inner", "An invented film (2025)", true, Some("f-outer")),
            listed("film", "An invented film (2025).mkv", false, Some("f-inner")),
            listed("loose", "An invented loose file.pdf", false, Some("a-live-folder")),
            listed("top", "An invented top file.txt", false, None),
        ];
        let ids: Vec<String> = trash_roots(items).into_iter().map(|item| item.id).collect();
        assert_eq!(ids, ["f-outer", "loose", "top"]);
    }

    #[test]
    fn the_same_row_twice_is_listed_once() {
        let items = vec![
            listed("a", "An invented note.txt", false, None),
            listed("a", "An invented note.txt", false, None),
        ];
        assert_eq!(trash_roots(items).len(), 1);
    }

    /// A listing without parents (an older server) keeps every row: nothing is hidden on a guess.
    #[test]
    fn rows_without_a_parent_are_all_kept() {
        let items = vec![
            listed("a", "An invented folder", true, None),
            listed("b", "An invented folder", true, None),
        ];
        assert_eq!(trash_roots(items).len(), 2);
    }

    #[test]
    fn a_row_without_an_id_is_left_out() {
        assert!(trash_item_from_meta(&json!({ "name_encrypted": "x" }), &key()).is_none());
        assert!(trash_item_from_meta(&json!({}), &key()).is_none());
    }
}
