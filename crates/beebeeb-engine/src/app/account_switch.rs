//! w26-account-switch (v5 bug 6): account A signed out and left its local data bound to it (a sign-out keeps it), and
//! account B starts sync on the same PC. B must start clean and never see A's names, so before the binding of step 7
//! A's data is removed, when it provably is another account's and nothing of it needs a person's answer.
//!
//! Only two USER IDS that differ prove another account: an owner recorded by an email alone, and unowned data, are
//! task 2267's cases (the ownership proof, nothing deleted). Anything that cannot be removed leaves A's owner record in
//! place, so the binding refuses B as it always did. The order: the folder's items (through the port), the files the
//! rows point at, then the one transaction that clears every row and the owner record.
//!
//! Only after that transaction (dc-014): the account's entries in desktop.toml ([`forget_in_settings`]; its folder
//! backups stay, tagged as its own), its share
//! pins and guide mark (that account's alone, never another's) and its vault key, if B's sign-in left it. A clear
//! that fails leaves every one of them as it was, and B is refused with words.
//!
//! The folder is not locked between the check and the removal, so the removal is told which paths were found empty
//! (`remove_synced_items`' `unasked`) and deletes only what it can prove synced and unchanged when it reaches each
//! item; an item made since refuses the switch, nothing deleted (w28).
//!
//! Must not: remove anything while a queued change, a staged copy, a held edit or a file of unknown content that may
//! hold bytes on this PC is left;
//! clear the owner record before every item is gone; log a name, a path, an email or an id.
//!
//! dc-111, "Discard and switch": when such a file keeps B out ([`super::SyncStartRefused::UnsentFileOfAnotherAccount`]),
//! the person may let it go. [`Engine::discard_and_switch_ask`] only reads: what would be lost (a count and up to
//! five names, `account_binding::NAMES_SHOWN`), so a Cancel changes nothing. [`Engine::discard_and_switch`] takes
//! that ask back and, under
//! the start's locks: refuses when what is unsent is no longer what the person saw; keeps A's working key in A's own
//! key slot (R4: a switch forgets no account's key slot); copies every unsent file into the kept folder ("Changes not
//! sent", the 1887 keep step: never over a name) and records that folder durably; takes each original out of the sync
//! folder only once its copy holds the same bytes; then starts as any start does, so the clear above runs in 014's
//! order.
//!
//! dc-RC-b, "Keep them aside": the removal also refuses at a file a person left in the folder that is no synced copy
//! (an ordinary file, a synced file changed since) and at a folder no row names. That start is refused as
//! [`super::SyncStartRefused::LeftoverFilesOfAnotherAccount`], and the person chooses: the discard above (it takes
//! these files too), or [`Engine::keep_aside_and_switch`], which copies each into a new, dated folder beside the sync
//! folder ("Beebeeb files from <that account's address>"), at its own path inside it, takes an original out only once
//! every copy holds the same bytes, and starts. Nothing is deleted without one of the two answers.
//!
//! RC3-1 (the Windows test machine, rc3/f1 f2): an answer finishes the switch. The answered work (the queued changes of the files
//! taken out, their staged copies, the edits held for review) is forgotten in one transaction
//! ([`StateDb::forget_work_in_the_folder`]) before the OS is asked to remove the synced items: the Windows purge
//! refuses while the database holds any of it. The kept folder's record is written with steps Windows accepts
//! ([`KeptRecordFs`]). If the removal still refuses, the previous account's synced rows and owner record stay.
//!
//! 0.9.4: a queued change's bytes can be in its staged copy alone: its file is not in the folder any more, or an
//! online-only one is there again. Such a change is asked about like a file in the folder ([`Left::only_copies`]), so a
//! start nobody answered for never forgets it. Both answers also copy every staged copy that differs from what was in the
//! folder ([`keep_staged_too`]); one that cannot be read refuses the answer and stays. Then the answer itself forgets the
//! work ([`Engine::forget_the_answered_work`]): the start after it would take the staged copies for new questions.
//! A staged copy no queued change names any more is asked about the same way, by the name of the file it was copied from.
//! One without such a name, sealed, or that cannot be read keeps the other account out: it stays where it is.
//!
//! dc-167, the account switcher (the owner 2026-11-21: a switch keeps the key, a sign-out forgets): every account signed
//! in on this PC keeps its session (token, owner, email, lock entries) in a parked slot of its own
//! ([`parked_slot_name`]) while another account is the current one, and its vault key in its R4 slot. A switch parks
//! the current session, moves the target's parked session into the install slot ([`AuthVault::bind_session_owner`]
//! then makes its kept key the working key) and restores it as a start would: no twelve words. The host then starts
//! sync, so step 7 clears the previous account's local data in 014's order, and an unsent file of it offers 111's
//! discard. Signing out of a parked account ends its server session and forgets its parked session and its key slot
//! only; the current account and every other one are left alone. The ids of parked accounts are listed in
//! [`PARKED_INDEX`] beside state.db (ids only: the emails stay in the credential store).

//!
//! macOS: the synced files are in a File Provider domain, not in the sync folder, so nothing is looked for in that
//! folder ([`SyncRootPort::items_are_in_system_storage`]). First A's Finder location goes, whole; macOS keeps what it
//! never handed over in a folder of its own, and the shell tells where. Then only the queue can hold unsent work. None:
//! the switch goes on. Some: the start is refused as `LeftoverFilesOfAnotherAccount`, and "Keep them aside" copies it
//! into the app's kept folder ([`Engine::keep_unsent_and_switch`]). A crash before the one transaction that clears A's
//! rows leaves them as they were, and the next start asks again; after it B's start finds no data. What was kept is saved
//! in desktop.toml before that transaction, so it is told also after a restart. When A stays signed in on this Mac, that
//! transaction saves its "Available offline" marks for its return (`state_db::kept_marks`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::lost_folder_keep::{KeptFromLostFolder, LostFolderWord, has_unsent_changes};
use super::{CredentialStores, Engine, LocalState};
use crate::account::SessionTransition;
use crate::account_binding::{DiscardAsk, DiscardDone, DiscardRefused, Identity, canonical_email, same_account};
use crate::config::DesktopConfig;
use crate::identity::EngineIdentity;
use crate::keychain::{AuthSecretStore, AuthVault, LockFlag};
use crate::sign_out::kept_names::{ASIDE_FOLDER_START, KeptRole, kept_relative_path};
use crate::signin::gate::GateState;
use crate::state_db::StateDb;
use crate::sync_root_port::{OsSyncRoots, SyncRootPort};

/// The reason a file that may hold unsent bytes keeps the switch out.
const GUARDED_FILE: &str = "guarded file";
/// The reason the OS removed nothing from the folder.
const ITEMS_STAY: &str = "the folder's items stay";
/// RC2-5: the previous account's waiting work is items in the folder (new files, edits) a person answers for.
const ITS_CHANGES_STAY: &str = "its changes stay in the folder";
/// RC2-5: the previous account's waiting work is new folders, and nothing of it holds a file.
const ITS_FOLDERS_STAY: &str = "its new folders stay";
/// macOS: the previous account's queue holds changes that were never sent.
const ITS_QUEUE_STAYS: &str = "its unsent changes stay";

impl<C: CredentialStores> Engine<C> {
    /// Step 7's part, first (S13): a folder backup an older version switched on has no owner. It goes to the account
    /// the local data is bound to, unless another account was used on this PC and nothing shows this one turned it on
    /// ([`Self::folders_of_no_certain_account`]); with no owner and no local data it is the account's
    /// that signed out of the older version last ([`Self::signed_out_last`]), or nobody can be told. Then it is off
    /// for everybody, and the Backups page says why. All before
    /// the binding records the session's account as the owner. Data whose owner cannot be told or compared keeps it
    /// unowned, backing up nothing: the binding refuses that start, or (an owner and a session both known by the same
    /// email alone) a later start that knows the id settles it. A settings file that cannot be written refuses the
    /// start when the binding would go on to record another account than the one the switches are for.
    pub(super) fn settle_older_backup_settings(
        &self,
        data: &LocalState,
        session: &Identity,
    ) -> Result<(), super::SyncStartRefused> {
        let owner = data
            .db
            .owner()
            .map_err(|_| super::SyncStartRefused::Other)?
            .filter(Identity::is_known);
        // Whose they are, and whether that is the session's own account. `None`: drop them.
        let (to, sessions_own) = match owner {
            Some(owner) if owner.user_id.is_some() => {
                let own = same_account(&owner, session) == Some(true);
                (Some(owner), own)
            }
            Some(owner) if same_account(&owner, session) == Some(true) && session.user_id.is_some() => {
                (Some(session.clone()), true)
            }
            Some(_) => return Ok(()),
            None if data.db.has_account_data().map_err(|_| super::SyncStartRefused::Other)? => return Ok(()),
            None if self.signed_out_last(session) => (Some(session.clone()), true),
            None => (None, false),
        };
        let unsure = match &to {
            Some(owner) => self
                .folders_of_no_certain_account(&data.db, owner)
                .map_err(|_| super::SyncStartRefused::Other)?,
            None => Vec::new(),
        };
        let settle = || {
            DesktopConfig::path_for(self.identity).and_then(|path| {
                DesktopConfig::update_at(&path, |config| {
                    if !config.has_unowned_backups() {
                        return (false, Ok(None));
                    }
                    let put_off = config.put_off_unowned_backups(&unsure);
                    // What the older version queued for them goes too: the queue sends it whatever the switch says.
                    for key in &put_off {
                        if data.db.purge_backup_source_ops(key).is_err() {
                            return (false, Err(super::SyncStartRefused::Other));
                        }
                    }
                    config.settle_unowned_backups(to.as_ref());
                    (true, Ok(Some(put_off.len())))
                })
            })
        };
        let mut written = settle();
        // Another program can hold the file for a moment.
        for _ in 0..5 {
            if written.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            written = settle();
        }
        match written {
            Ok(Err(refused)) => Err(refused),
            Ok(Ok(None)) => Ok(()),
            Ok(Ok(Some(off))) => {
                let kept = to.is_some();
                tracing::info!(kept, off, "backup: switches from an older version were settled");
                Ok(())
            }
            Err(_) => {
                tracing::warn!(sessions_own, "backup: switches from an older version were not settled");
                if sessions_own {
                    Ok(())
                } else {
                    Err(super::SyncStartRefused::Other)
                }
            }
        }
    }

    /// Whether `session` is the account that signed out of 0.8.25 last: that version wrote its email into the settings at
    /// each sign-out, and this one never writes it. That sign-out emptied the local data, so nothing else says whose
    /// the switches in the settings are.
    fn signed_out_last(&self, session: &Identity) -> bool {
        let last = DesktopConfig::load_for(self.identity)
            .ok()
            .and_then(|config| config.last_signed_in_email);
        match (last.as_deref(), session.email.as_deref()) {
            (Some(last), Some(now)) => session.user_id.is_some() && canonical_email(last) == canonical_email(now),
            _ => false,
        }
    }

    /// The known folders whose older switch may not be `owner`'s, the account the data in `db` is bound to. An older
    /// version kept these switches when another account signed in and backed up for that one too. So once another
    /// account was used here, a switch is `owner`'s only when it was turned on over this account's own data (the setup
    /// time the switch records there). Another account was used here when one is listed on this PC, or when this
    /// database was cleared before for the next account: that clear leaves the domain-gone mark on every OS, and it
    /// outlives a plain sign-out.
    fn folders_of_no_certain_account(&self, db: &StateDb, owner: &Identity) -> rusqlite::Result<Vec<&'static str>> {
        let others = db.finder_domain_gone()?
            || self
                .parked_ids()
                .iter()
                .any(|id| owner.user_id.as_deref() != Some(id.as_str()));
        let mut unsure = Vec::new();
        if others {
            for folder in crate::known_folder::KNOWN_FOLDERS {
                if db.backup_pass_mark(folder.key)?.setup_at_ms.is_none() {
                    unsure.push(folder.key);
                }
            }
        }
        Ok(unsure)
    }

    /// Step 7's part: see the module. A no-op unless `data` is recorded as another account's by user id. Best effort in
    /// the sense that a failure changes nothing the binding reads: the start then refuses as before. `Some` when it
    /// stopped at files of the previous account that a person can answer for: one that may hold bytes never sent
    /// (w29), or files it left that are no synced copies (dc-RC-b). The refusal then says what to do.
    pub(super) fn clear_the_previous_account(
        &self,
        data: &LocalState,
        session: &Identity,
        sync_root: &Path,
        port: &dyn SyncRootPort,
    ) -> Option<super::SyncStartRefused> {
        let owner = data.db.owner().ok().flatten();
        let other_account = match (owner.as_ref().and_then(|o| o.user_id.as_deref()), session.user_id.as_deref()) {
            (Some(recorded), Some(now)) => recorded != now,
            _ => false,
        };
        if !other_account {
            if port.items_are_in_system_storage() {
                // An answer that failed for the other account says nothing about this one.
                self.set_changes_not_kept(None);
            }
            return None;
        }
        let previous = owner.as_ref()?;
        let mut removed = self.remove_the_previous_account(data, previous, sync_root, port);
        // dc-175, RC2-5: folders that hold no file a person left are nothing to keep: folders no row names, and the
        // new folders it queued while sync was paused. The empty ones go (only `remove_dir`, so a folder still holding
        // anything stays) and the removal is asked once more.
        if (removed == Err(ITEMS_STAY) || removed == Err(ITS_FOLDERS_STAY))
            && discard_offered_on_this_os()
            && let Ok(left) = in_the_way(self.identity, &data.db, sync_root, port)
            && left.files.is_empty()
            && left.only_copies.is_empty()
            && !left.folders.is_empty()
        {
            tracing::info!(folders = left.folders.len(), "account switch: empty folders the previous account left go");
            let _ = take_out(sync_root, &[], &left.folders);
            removed = self.remove_the_previous_account(data, previous, sync_root, port);
        }
        match removed {
            Ok(()) => {
                tracing::info!("account switch: the previous account's local data was removed");
                None
            }
            Err(why) => {
                tracing::warn!(why, "account switch: the previous account's local data stays");
                match why {
                    GUARDED_FILE => Some(super::SyncStartRefused::UnsentFileOfAnotherAccount),
                    ITS_QUEUE_STAYS => Some(super::SyncStartRefused::LeftoverFilesOfAnotherAccount),
                    // Only where the person's answer can finish the switch, and only when something of theirs is
                    // there to answer for: any other refusal of the removal stays the plain one.
                    ITEMS_STAY
                        if discard_offered_on_this_os()
                            && left_by_a_person(&data.db, sync_root, port, true).is_ok_and(|left| !left.is_empty()) =>
                    {
                        Some(super::SyncStartRefused::LeftoverFilesOfAnotherAccount)
                    }
                    // RC2-5: its changes are items in the folder; what is there is the person's to keep or discard.
                    ITS_CHANGES_STAY | ITS_FOLDERS_STAY
                        if discard_offered_on_this_os()
                            && in_the_way(self.identity, &data.db, sync_root, port).is_ok_and(|left| !left.is_empty()) =>
                    {
                        Some(super::SyncStartRefused::LeftoverFilesOfAnotherAccount)
                    }
                    _ => None,
                }
            }
        }
    }

    fn remove_the_previous_account(
        &self,
        data: &LocalState,
        previous: &Identity,
        sync_root: &Path,
        port: &dyn SyncRootPort,
    ) -> Result<(), &'static str> {
        let db = &data.db;
        if port.items_are_in_system_storage() {
            // The location first: while it is there, Finder can still hand over a change.
            port.remove_synced_items(db, sync_root, &[]).map_err(|_| ITEMS_STAY)?;
            if has_unsent_changes(db)? {
                return Err(ITS_QUEUE_STAYS);
            }
            return self.forget_its_data_then_its_copies(db, previous, sync_root);
        }
        let mut unasked = Vec::new();
        let mut answered = false;
        if let Some(kind) = db.work_waiting_for_a_person().map_err(|_| "unreadable")? {
            // RC2-5: work whose every byte is an item in the folder is settled when those items hold nothing: what is
            // still there with bytes refuses, and so does a change whose bytes are in its staged copy alone.
            let settled = discard_offered_on_this_os()
                .then(|| its_changes(self.identity, db, sync_root, port))
                .transpose()
                .map_err(|_| "unreadable")?
                .flatten();
            let Some(changes) = settled else { return Err(kind) };
            if !changes.files.is_empty() || !only_in_staged(&changes.staged, &changes.files).is_empty() {
                return Err(ITS_CHANGES_STAY);
            }
            if !changes.folders.is_empty() {
                return Err(ITS_FOLDERS_STAY);
            }
            unasked = changes.gone;
            answered = true;
        }
        // A file of unknown content keeps B out only while its item in the folder may hold bytes (an edit of A's
        // nobody sent). With none on this PC there is nothing a person could lose: the row goes with the others.
        let guarded = db.guarded_paths().map_err(|_| "unreadable")?;
        // w29: an item that is there and holds no bytes (a cloud placeholder nothing was fetched into) is a synced
        // item like any other: the removal deletes it after proving that, holding it. Only a path with no item at all
        // is `unasked`: whatever is found there later was made since and refuses the switch.
        for path in &guarded {
            let nothing_there = matches!(
                sync_root.join(path.trim_start_matches('/')).symlink_metadata(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            );
            // An OS that cannot tell (the port's default says `true`) is believed only for an item that is there: a
            // path with no item cannot hold an unsent edit, so the refusal stays the plain `OtherAccountsData`.
            if port.may_hold_bytes(sync_root, path) && !nothing_there {
                return Err(GUARDED_FILE);
            }
            if nothing_there {
                unasked.push(path.clone());
            }
        }
        // RC3-1 (the Windows test machine, rc3/f1): the answered work is forgotten before the removal is asked. The OS's removal
        // (the Windows purge) refuses, before it looks at the folder, while the database holds a queued change or a
        // file that is not at rest; left there, every answered switch ended in the plain refusal. From here on the
        // previous account's rows describe only what is still in the folder.
        if answered {
            self.forget_the_answered_work(db)?;
        }
        // Also what an earlier switch forgot and could not delete before the app ended.
        self.remove_the_left_copies(db, sync_root)?;
        if db.has_account_data().map_err(|_| "unreadable")? {
            port.remove_synced_items(db, sync_root, &unasked).map_err(|_| ITEMS_STAY)?;
        }
        // The files go first and the rows only when every file is gone (`local_state_file_paths`): a copy that cannot
        // be removed leaves A's rows and owner record as they were, so the switch is refused and can be tried again.
        let files = db.local_state_file_paths().map_err(|_| "unreadable")?;
        self.remove_its_copies(&files, sync_root)?;
        db.clear_account_data(false).map_err(|_| "the rows stay")?;
        self.forget_the_rest_of(db, previous);
        Ok(())
    }

    /// The previous account's waiting work goes, once nothing of it is only on this PC: an answer kept it, or there was
    /// nothing to keep. A no-op when none waits.
    fn forget_the_answered_work(&self, db: &StateDb) -> Result<(), &'static str> {
        if db.work_waiting_for_a_person().map_err(|_| "unreadable")?.is_none() {
            return Ok(());
        }
        if !db.forget_work_in_the_folder().map_err(|_| "unreadable")? {
            return Err("its work changed");
        }
        tracing::info!("account switch: the previous account's answered changes were forgotten");
        Ok(())
    }

    /// The staged copies of the work that was forgotten go: they hold nothing the answer did not keep. One that is not
    /// ours to delete stays. One that cannot be deleted now refuses the switch, which tries it again; until then the list
    /// of them stays.
    fn remove_the_left_copies(&self, db: &StateDb, sync_root: &Path) -> Result<(), &'static str> {
        let mut left = db.copies_left_by_a_switch().map_err(|_| "unreadable")?;
        left.retain(|path| crate::is_disposable_cache_path(self.identity, Path::new(path)));
        self.remove_its_copies(&left, sync_root)?;
        db.forget_copies_left_by_a_switch().map_err(|_| "unreadable")
    }

    /// macOS: the rows first. Until they are gone the staged copies are the previous account's to send; a copy that is
    /// left after them is no row's, and the engine's next start removes it.
    fn forget_its_data_then_its_copies(
        &self,
        db: &StateDb,
        previous: &Identity,
        sync_root: &Path,
    ) -> Result<(), &'static str> {
        let files = db.local_state_file_paths().map_err(|_| "unreadable")?;
        let user_id = previous.user_id.as_deref().unwrap_or_default();
        let stays_signed_in = self.parked_ids().iter().any(|id| id == user_id);
        db.clear_account_data_of(user_id, stays_signed_in).map_err(|_| "the rows stay")?;
        self.forget_the_rest_of(db, previous);
        if let Err(why) = self.remove_its_copies(&files, sync_root) {
            tracing::warn!(why, "account switch: a copy of the previous account's is left for the next start");
        }
        Ok(())
    }

    /// The last part of the switch, after the one transaction that cleared every row and the owner record: what is kept of
    /// the previous account elsewhere on this PC. Until that transaction commits, B is still refused, and A's settings,
    /// share pins and key are all still here (dc-014), so A signs back in to what it left. The app ending at any moment
    /// leaves A's data with its owner, or none of it.
    fn forget_the_rest_of(&self, db: &StateDb, previous: &Identity) {
        self.wipe_thumb_cache_at_session_end(); // A's thumbnails (079); the cache is keyed by this install's slot.
        self.wipe_preview_store_at_session_end();
        // The sealed pieces of A's uploads that were on their way (`engine_bridge/upload_goes_on.rs`): their rows are gone.
        let _ = std::fs::remove_dir_all(self.config.state_dir.join("going-out"));
        // Forgotten last, only once A's data is gone. A failure here no longer keeps B out (the owner record is B's
        // to take now): what is left is A's alone, keyed by A's id, and B never reads it.
        if let Err(why) = self.forget_its_settings(previous) {
            tracing::warn!(why, "account switch: the previous account's settings stay");
        }
        if let Some(user_id) = previous.user_id.as_deref() {
            if db.forget_share_trust_rows(user_id).is_err() {
                tracing::warn!("account switch: the previous account's share marks stay");
            }
            self.forget_its_key(user_id);
        }
    }

    /// The staged and cached copies the forgotten rows named, outside the sync folder. RC2-5: a queued change's
    /// payload may be its item in the sync folder: the person answered for those (or they hold nothing), and this
    /// never deletes in the folder. Every path is tried; the first that could not go is the error.
    fn remove_its_copies(&self, paths: &[String], sync_root: &Path) -> Result<(), &'static str> {
        let mut stays = Ok(());
        for path in paths {
            let path = Path::new(path);
            if path.starts_with(sync_root) {
                continue;
            }
            // Gone already, also when the system cleaned up its whole folder: there is nothing to ask about it.
            if matches!(path.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound) {
                continue;
            }
            if !crate::is_disposable_cache_path(self.identity, path) {
                stays = stays.and(Err("a cached file is not ours to delete"));
                continue;
            }
            match std::fs::remove_file(path) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => stays = stays.and(Err("a cached file stays")),
            }
        }
        stays
    }

    /// The previous account's vault key, if the credential store still holds it: a token-only sign-in of B leaves a
    /// key tagged with A's id in place (`key_owner::remove_foreign_key`; the loader refuses it for B), so that a clear
    /// that fails leaves A able to sign back in without the twelve words. Removed only here, after A's data is gone,
    /// and only while its tag is still A's: B's own key (or one of unknown owner) is never touched.
    fn forget_its_key(&self, user_id: &str) {
        let mut vault = self.vault();
        let its = vault
            .vault_key_owner()
            .ok()
            .flatten()
            .is_some_and(|tag| crate::signin::key_owner::tag_is_account(&tag, user_id));
        if its && vault.delete_vault_key_and_owner().is_err() {
            tracing::warn!("account switch: the previous account's key stays (another sign-in removes it)");
        }
    }

    /// The account's entries in desktop.toml that go with its data: its selective-sync ids and the address the sign-in
    /// form prefills (see [`forget_in_settings`]).
    /// After the owner record went (dc-014), so a clear that fails leaves A's settings untouched.
    fn forget_its_settings(&self, previous: &Identity) -> Result<(), &'static str> {
        let path = DesktopConfig::path_for(self.identity).map_err(|_| "the settings stay")?;
        DesktopConfig::update_at(&path, |config| {
            let changed = forget_in_settings(config, previous);
            (changed, ())
        })
        .map_err(|_| "the settings stay")
    }
}

/// `previous`'s entries out of `config`: the selective-sync ids (folder ids of its vault, meaningless for another
/// account), and the prefilled address when it is its own. Its folder backups stay: they carry its tag, only it sees
/// them, and it finds them on again when it signs in (S13). Whether anything changed.
fn forget_in_settings(config: &mut DesktopConfig, previous: &Identity) -> bool {
    let mut changed = false;
    if config.excluded_folder_ids.take().is_some() {
        changed = true;
    }
    let prefilled_is_its = match (config.last_signed_in_email.as_deref(), previous.email.as_deref()) {
        (Some(prefilled), Some(email)) => canonical_email(prefilled) == canonical_email(email),
        _ => false,
    };
    if prefilled_is_its {
        config.last_signed_in_email = None;
        changed = true;
    }
    changed
}

impl<C: CredentialStores> Engine<C> {
    /// What "Discard and switch" would lose. Only reads: a Cancel (dropping the answer) leaves every row, item, key
    /// and setting as it was.
    pub fn discard_and_switch_ask(&self, sync_root: &Path) -> Result<DiscardAsk, DiscardRefused> {
        if !discard_offered_on_this_os() {
            return Err(DiscardRefused::Unsupported);
        }
        self.discard_ask_on(sync_root, &OsSyncRoots::new(self.identity))
    }

    /// See the module: the confirmed `ask`, kept, cleared and switched, or nothing changed.
    pub fn discard_and_switch(&self, ask: &DiscardAsk, sync_root: PathBuf) -> Result<DiscardDone, DiscardRefused> {
        if !discard_offered_on_this_os() {
            return Err(DiscardRefused::Unsupported);
        }
        self.discard_on(ask, sync_root, &OsSyncRoots::new(self.identity))
    }

    /// [`Engine::discard_and_switch_ask`] with the OS's answers from `port`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn discard_and_switch_ask_with(
        &self,
        sync_root: &Path,
        port: &dyn SyncRootPort,
    ) -> Result<DiscardAsk, DiscardRefused> {
        self.discard_ask_on(sync_root, port)
    }

    /// [`Engine::discard_and_switch`] with the OS's answers from `port`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn discard_and_switch_with(
        &self,
        ask: &DiscardAsk,
        sync_root: PathBuf,
        port: &dyn SyncRootPort,
    ) -> Result<DiscardDone, DiscardRefused> {
        self.discard_on(ask, sync_root, port)
    }

    fn discard_ask_on(&self, sync_root: &Path, port: &dyn SyncRootPort) -> Result<DiscardAsk, DiscardRefused> {
        let (db, _previous) = self.previous_accounts_data()?;
        let paths = in_the_way(self.identity, &db, sync_root, port)?.asked_about();
        if paths.is_empty() {
            return Err(DiscardRefused::NothingToDiscard);
        }
        Ok(DiscardAsk::of(paths))
    }

    fn discard_on(
        &self,
        ask: &DiscardAsk,
        sync_root: PathBuf,
        port: &dyn SyncRootPort,
    ) -> Result<DiscardDone, DiscardRefused> {
        let kept = self.runtime.block_on(async {
            let _step = self.transition.lock().await;
            let slot = self.acct.engine.lock().await;
            if slot.as_ref().is_some_and(|runner| runner.is_running()) {
                return Err(DiscardRefused::SyncRunning);
            }
            let (db, previous) = self.previous_accounts_data()?;
            let left = in_the_way(self.identity, &db, &sync_root, port)?;
            if left.asked_about() != ask.paths {
                return Err(DiscardRefused::Changed);
            }
            self.keep_its_key_in_its_slot(&previous)?;
            let root = self.kept_root().ok_or(DiscardRefused::KeepFailed)?;
            let sources: Vec<PathBuf> = left.files.iter().map(|path| item_at(&sync_root, path)).collect();
            let (kept_in, copies) = keep_copies(&root, &left.files, &sources).map_err(|why| {
                tracing::warn!(why, "discard and switch: nothing was removed");
                DiscardRefused::KeepFailed
            })?;
            let staged_too = keep_staged_too(&kept_in, &left, &copies).map_err(|why| {
                tracing::warn!(why, "discard and switch: nothing was removed");
                let _ = std::fs::remove_dir_all(&kept_in);
                DiscardRefused::KeepFailed
            })?;
            self.record_kept(Some(&kept_in), None, &previous)?;
            // Every copy is proven before the first original goes: a file that changed since keeps everything here.
            let Some(originals) = every_copy_holds_the_same(&sources, &copies) else {
                return Err(DiscardRefused::Changed);
            };
            take_out(&sync_root, &originals, &left.folders)?;
            self.forget_what_was_kept(&db, &sync_root)?;
            Ok((kept_in, copies.len() + staged_too))
        });
        // RC3-1: the host's own line hides the reason; this one names it (a fixed word, never a name).
        let (kept_in, kept) = kept.inspect_err(|why| {
            tracing::warn!(kind = refusal_kind(why), "discard and switch: refused, nothing was taken out");
        })?;
        tracing::info!(kept, "discard and switch: the unsent files were kept; the switch goes on");
        // The plain start, after the locks: step 7 now finds nothing unsent and clears in 014's order.
        let start = self.start_on(sync_root, port);
        Ok(DiscardDone { kept_in, kept, start })
    }

    /// dc-RC-b, "Keep them aside": see the module. Every file of the previous account that keeps the switch out moves
    /// into a new folder beside the sync folder, then the start runs. `Err`: nothing left the sync folder, except
    /// after `KeepFailed` from a removal that stopped midway, refused by the OS or at a file saved in that moment (every
    /// file is then in the new folder, some in both).
    pub fn keep_aside_and_switch(&self, sync_root: PathBuf) -> Result<DiscardDone, DiscardRefused> {
        if !discard_offered_on_this_os() && !cfg!(target_os = "macos") {
            return Err(DiscardRefused::Unsupported);
        }
        crate::file_provider_port::install_from(&*self.host);
        self.keep_aside_on(sync_root, &OsSyncRoots::new(self.identity))
    }

    /// [`Engine::keep_aside_and_switch`] with the OS's answers from `port`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn keep_aside_and_switch_with(
        &self,
        sync_root: PathBuf,
        port: &dyn SyncRootPort,
    ) -> Result<DiscardDone, DiscardRefused> {
        self.keep_aside_on(sync_root, port)
    }

    /// "Go on anyway" on a Mac, after [`LostFolderWord::Unreadable`] named the files that could not be read:
    /// [`Engine::keep_aside_and_switch`] without them. One of them that can be read by now is kept like the rest; another
    /// one that cannot is asked about first.
    pub fn keep_the_rest_and_switch(&self, sync_root: PathBuf) -> Result<DiscardDone, DiscardRefused> {
        crate::file_provider_port::install_from(&*self.host);
        self.keep_the_rest_on(sync_root, &OsSyncRoots::new(self.identity))
    }

    /// [`Engine::keep_the_rest_and_switch`] with the OS's answers from `port`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn keep_the_rest_and_switch_with(
        &self,
        sync_root: PathBuf,
        port: &dyn SyncRootPort,
    ) -> Result<DiscardDone, DiscardRefused> {
        self.keep_the_rest_on(sync_root, port)
    }

    fn keep_the_rest_on(&self, sync_root: PathBuf, port: &dyn SyncRootPort) -> Result<DiscardDone, DiscardRefused> {
        if !port.items_are_in_system_storage() {
            return Err(DiscardRefused::Unsupported);
        }
        self.keep_unsent_and_switch(sync_root, port, &self.copies_told_unreadable())
    }

    /// "Keep them aside" on a Mac: every change in the previous account's queue is copied into a new folder in the app's
    /// kept folder, that folder and what is in it are recorded, then its data goes and the start runs. What was kept, and
    /// what could not be, is told as a lost folder's changes are ([`Engine::lost_folder_word`]). `Err`: the queue and its
    /// copies are as they were; after `KeepFailed` the question that opens again says so, and names the files that could not
    /// be read. `without`: the staged copies the person goes on without.
    fn keep_unsent_and_switch(
        &self,
        sync_root: PathBuf,
        port: &dyn SyncRootPort,
        without: &[PathBuf],
    ) -> Result<DiscardDone, DiscardRefused> {
        let mut unreadable = None;
        let kept = self.runtime.block_on(async {
            let _step = self.transition.lock().await;
            let slot = self.acct.engine.lock().await;
            if slot.as_ref().is_some_and(|runner| runner.is_running()) {
                return Err(DiscardRefused::SyncRunning);
            }
            let (db, previous) = self.previous_accounts_data()?;
            port.remove_synced_items(&db, &sync_root, &[]).map_err(|_| DiscardRefused::KeepFailed)?;
            if !has_unsent_changes(&db).map_err(|_| DiscardRefused::Unreadable)? {
                return Err(DiscardRefused::NothingToDiscard);
            }
            self.keep_its_key_in_its_slot(&previous)?;
            let sealed_to = self
                .config
                .state_dir
                .join(format!("unsent-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")));
            let keeping = self.keep_what_waits(&db, &sync_root, &sealed_to, true, true, without).map_err(|nothing| {
                tracing::warn!(
                    why = nothing.why,
                    unreadable = nothing.unreadable.names.len(),
                    "keep aside: nothing was removed"
                );
                unreadable = Some(nothing.unreadable).filter(|files| !files.names.is_empty());
                DiscardRefused::KeepFailed
            })?;
            if let Err(why) = self.record_kept(keeping.kept.folder.as_deref(), Some(&keeping.kept), &previous) {
                self.take_kept_record_back(keeping.kept.folder.as_deref());
                keeping.undo();
                return Err(why);
            }
            self.forget_its_data_then_its_copies(&db, &previous, &sync_root).map_err(|why| {
                tracing::warn!(why, "keep aside: the copies were made; the previous account's local data stays");
                self.take_kept_record_back(None);
                DiscardRefused::KeepFailed
            })?;
            Ok(keeping.kept)
        });
        let kept = kept.inspect_err(|why| {
            tracing::warn!(kind = refusal_kind(why), "keep aside: refused");
            let word = unreadable.take().map_or(LostFolderWord::NotKept, LostFolderWord::Unreadable);
            self.set_changes_not_kept((*why == DiscardRefused::KeepFailed).then_some(word));
        })?;
        tracing::info!(
            files = kept.files,
            others = kept.others,
            sealed = kept.sealed,
            damaged = kept.damaged,
            "keep aside: the previous account's unsent changes were kept; the switch goes on"
        );
        let (kept_in, files) = (kept.folder.clone().unwrap_or_default(), kept.files + kept.damaged);
        self.set_lost_folder_word(Some(LostFolderWord::Kept(kept)));
        let start = self.start_on(sync_root, port);
        Ok(DiscardDone { kept_in, kept: files, start })
    }

    fn keep_aside_on(&self, sync_root: PathBuf, port: &dyn SyncRootPort) -> Result<DiscardDone, DiscardRefused> {
        if port.items_are_in_system_storage() {
            return self.keep_unsent_and_switch(sync_root, port, &[]);
        }
        // S14: files found by a new install are no other account's; they have a way aside of their own.
        if let Some((kept_in, kept)) = self.keep_found_files_aside(&sync_root, port)? {
            let start = self.start_on(sync_root, port);
            return Ok(DiscardDone { kept_in, kept, start });
        }
        let kept = self.runtime.block_on(async {
            let _step = self.transition.lock().await;
            let slot = self.acct.engine.lock().await;
            if slot.as_ref().is_some_and(|runner| runner.is_running()) {
                return Err(DiscardRefused::SyncRunning);
            }
            let (db, previous) = self.previous_accounts_data()?;
            let left = in_the_way(self.identity, &db, &sync_root, port)?;
            if left.is_empty() {
                return Err(DiscardRefused::NothingToDiscard);
            }
            self.keep_its_key_in_its_slot(&previous)?;
            let name = aside_folder_name(&previous, chrono::Local::now().date_naive());
            let (aside, copies) = copy_aside(&sync_root, &name, &left).map_err(|why| {
                tracing::warn!(why, "keep aside: nothing was removed");
                DiscardRefused::KeepFailed
            })?;
            let staged_too = keep_staged_too(&aside, &left, &copies).map_err(|why| {
                tracing::warn!(why, "keep aside: nothing was removed");
                let _ = std::fs::remove_dir_all(&aside);
                DiscardRefused::KeepFailed
            })?;
            let sources: Vec<PathBuf> = left.files.iter().map(|path| item_at(&sync_root, path)).collect();
            let Some(originals) = every_copy_holds_the_same(&sources, &copies) else {
                // The new folder holds copies only, made by this call: every original is still in the sync folder.
                let _ = std::fs::remove_dir_all(&aside);
                return Err(DiscardRefused::Changed);
            };
            take_out(&sync_root, &originals, &left.folders)?;
            self.forget_what_was_kept(&db, &sync_root)?;
            Ok((aside, copies.len() + staged_too))
        });
        let (kept_in, kept) = kept.inspect_err(|why| {
            tracing::warn!(kind = refusal_kind(why), "keep aside: refused, nothing was taken out");
        })?;
        tracing::info!(kept, "keep aside: the previous account's files are beside the sync folder; the switch goes on");
        let start = self.start_on(sync_root, port);
        Ok(DiscardDone { kept_in, kept, start })
    }

    /// The answer's last step, under its locks: every byte of the waiting work is in the new folder. A failure leaves the
    /// staged copies and their rows, and the next start asks about them again.
    fn forget_what_was_kept(&self, db: &StateDb, sync_root: &Path) -> Result<(), DiscardRefused> {
        self.forget_the_answered_work(db).map_err(|why| {
            tracing::warn!(why, "account switch: the copies were made; the previous account's local data stays");
            DiscardRefused::KeepFailed
        })?;
        // The rows are gone, so the answer stands. A copy that could not go is on the list: the start right after this
        // tries it again.
        let _ = self.remove_the_left_copies(db, sync_root);
        Ok(())
    }

    /// The local data, when it is recorded as another account's by user id (the only proof the switch accepts).
    fn previous_accounts_data(&self) -> Result<(StateDb, Identity), DiscardRefused> {
        let identity = match crate::signin::start::keys_for_engine_start(&self.acct) {
            Ok((_keys, identity)) => self.with_recorded_user_id(identity),
            Err(_) => return Err(DiscardRefused::NothingToDiscard),
        };
        let path = crate::state_paths::state_db_path_from_state_dir(&self.config.state_dir);
        if !path.exists() {
            return Err(DiscardRefused::NothingToDiscard);
        }
        let db = StateDb::open(&path).map_err(|_| DiscardRefused::Unreadable)?;
        let owner = db.owner().map_err(|_| DiscardRefused::Unreadable)?;
        match owner {
            Some(previous)
                if previous.user_id.is_some()
                    && identity.user_id.is_some()
                    && previous.user_id != identity.user_id =>
            {
                Ok((db, previous))
            }
            _ => Err(DiscardRefused::NothingToDiscard),
        }
    }

    /// R4: a switch forgets no account's key slot. When the working key is the previous account's, it is first kept
    /// in that account's own slot (and read back), so 014's last step, which removes only the working copy, leaves A
    /// able to sign back in without the twelve words. Any other working key, and every slot, is left alone.
    fn keep_its_key_in_its_slot(&self, previous: &Identity) -> Result<(), DiscardRefused> {
        let Some(user_id) = previous.user_id.as_deref() else { return Ok(()) };
        let vault = self.vault();
        let its = vault
            .vault_key_owner()
            .map_err(|_| DiscardRefused::KeyNotKept)?
            .is_some_and(|tag| crate::signin::key_owner::tag_is_account(&tag, user_id));
        if !its || !vault.has_vault_key().unwrap_or(false) {
            return Ok(());
        }
        vault.bind_vault_key_owner(user_id).map_err(|_| DiscardRefused::KeyNotKept)?;
        let store = self.stores.for_account(self.identity, &self.config.account_id);
        match store.load_account_key(user_id) {
            Ok(Some(_)) => Ok(()),
            _ => Err(DiscardRefused::KeyNotKept),
        }
    }

    /// The 1887 kept folder ("Changes not sent"). A test keeps under its own state folder.
    pub(super) fn kept_root(&self) -> Option<PathBuf> {
        #[cfg(test)]
        return Some(self.config.state_dir.join(crate::sign_out::kept_names::KEPT_FOLDER_NAME));
        #[cfg(not(test))]
        crate::sign_out::kept_names::kept_root_for_this_app(self.identity)
    }

    /// The folders with unsent files that the signed-in account is shown, read in the session `turn`, each with whether it
    /// is certainly this account's: its own, or one an older version kept while no other account was used on this PC.
    /// Empty for any other session, or while its keys are not in memory. BLOCKS (the disk): a worker's.
    pub fn kept_unsent_folders_for(&self, turn: crate::account::SessionGeneration) -> Vec<(String, bool)> {
        let Ok(owner) = self.session_identity() else {
            return Vec::new();
        };
        let mut folders = DesktopConfig::load_for(self.identity)
            .map(|mut config| {
                config.leave_out_gone_copies(|folder| Path::new(folder).is_dir());
                config.kept_unsent_for(&owner)
            })
            .unwrap_or_default();
        if folders.iter().any(|(_, own)| !own) {
            let alone = self.parked_ids().iter().all(|id| owner.user_id.as_deref() == Some(id.as_str()))
                && self
                    .local_state()
                    .is_ok_and(|state| matches!(state.with(|db| db.finder_domain_gone()), Ok(Ok(false))));
            folders.iter_mut().for_each(|(_, own)| *own |= alone);
        }
        if self.session_turn() != turn {
            return Vec::new();
        }
        folders
    }

    /// Dismiss of the line of `folder`, shown by [`Self::kept_unsent_folders_for`] in the session `turn`: it is not named
    /// again. Never another account's; the folder and what is in it stay. BLOCKS (the disk): a worker's.
    pub fn forget_kept_unsent_folder_for(
        &self,
        turn: crate::account::SessionGeneration,
        folder: &str,
    ) -> Result<(), String> {
        let owner = self.session_identity().map_err(|refused| refused.kind().to_string())?;
        if self.session_turn() != turn {
            return Ok(());
        }
        DesktopConfig::update_for(self.identity, |config| (config.forget_kept_unsent(&owner, folder), ()))
    }

    /// 1887 W9: the folder is recorded with a write that survives a power loss, before anything is removed.
    /// `kept`: what the window still has to tell of it, in the same write. `whose`: the account whose unsent files it
    /// holds; one PC has one settings file, so the folder is tagged with it (`note_kept_unsent`).
    fn record_kept(
        &self,
        kept_in: Option<&Path>,
        kept: Option<&KeptFromLostFolder>,
        whose: &Identity,
    ) -> Result<(), DiscardRefused> {
        let path = DesktopConfig::path_for(self.identity).map_err(|_| DiscardRefused::KeepFailed)?;
        let folder = kept_in.map(|folder| folder.to_string_lossy().into_owned());
        let untold = kept.map(KeptFromLostFolder::to_note);
        DesktopConfig::update_at_durable_with(
            &path,
            |config| {
                if let Some(folder) = folder {
                    config.note_kept_unsent(Some(whose), folder);
                }
                if untold.is_some() {
                    config.kept_unsent_untold = untold;
                }
                (true, ())
            },
            &KeptRecordFs,
        )
        .map_err(|_| DiscardRefused::KeepFailed)
    }

    /// The keep did not finish: there is nothing to tell, and `undone`, its folder, goes again. (A durable write can fail
    /// after its change is in the file.)
    fn take_kept_record_back(&self, undone: Option<&Path>) {
        let undone = undone.map(|folder| folder.to_string_lossy().into_owned());
        let taken = DesktopConfig::update_for(self.identity, |config| {
            let mut changed = config.kept_unsent_untold.take().is_some();
            if let Some(undone) = undone.as_deref() {
                let before = config.kept_unsent_of.len();
                config.kept_unsent_of.retain(|_, folder| folder != undone);
                changed |= config.kept_unsent_of.len() != before;
                if config.kept_unsent_folder.as_deref() == Some(undone) {
                    config.kept_unsent_folder = None;
                    changed = true;
                }
            }
            (changed, ())
        });
        if taken.is_err() {
            tracing::warn!("keep aside: the record of a keep that did not finish stays");
        }
    }
}

/// RC3-1 (the Windows test machine, rc3/f2): the durable write's file-system steps, as they work on every OS this runs on.
/// `config::RealConfigFs` flushes the new file through a handle opened for reading and opens the directory as a file;
/// Windows refuses both ("Access is denied"), so every "Discard and switch" there ended after its copy was made and
/// before anything was taken out. Here the file is flushed through a handle opened for writing. The directory is
/// flushed where the OS has that (unix); on Windows the rename is NTFS's own journalled step, and the flush of the
/// directory is tried and never refuses the record.
struct KeptRecordFs;

impl crate::config::ConfigFs for KeptRecordFs {
    fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        crate::config::ConfigFs::write(&crate::config::RealConfigFs, path, bytes)
    }
    fn sync_file(&self, path: &Path) -> std::io::Result<()> {
        std::fs::OpenOptions::new().write(true).open(path)?.sync_all()
    }
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::rename(from, to)
    }
    #[cfg(unix)]
    fn sync_dir(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    fn sync_dir(&self, dir: &Path) -> std::io::Result<()> {
        let _ = std::fs::File::open(dir).and_then(|directory| directory.sync_all());
        Ok(())
    }
}

/// A refused answer's reason for a log line: a fixed word, never a name or a path.
// words for the log
fn refusal_kind(why: &DiscardRefused) -> &'static str {
    match why {
        DiscardRefused::Unsupported => "not on this os",
        DiscardRefused::NothingToDiscard => "nothing to answer for",
        DiscardRefused::SyncRunning => "sync is running",
        DiscardRefused::Changed => "the files changed",
        DiscardRefused::KeyNotKept => "the key was not kept",
        DiscardRefused::KeepFailed => "a copy or its record failed",
        DiscardRefused::Unreadable => "unreadable",
        DiscardRefused::OtherWork => "other work waits",
    }
}

/// Only where the OS can remove another account's synced items (`SyncRootPort::remove_synced_items`) can a switch
/// finish: elsewhere taking the files out would change nothing about the refusal.
pub(super) fn discard_offered_on_this_os() -> bool {
    cfg!(any(target_os = "windows", test, feature = "test-support"))
}

/// dc-RC-b: what a person left in the folder that the removal never deletes, by path under the folder (`/` between
/// names): the files the OS says so of ([`SyncRootPort::left_by_a_person`]), and the folders no row names (made
/// beside the synced ones: the removal refuses at one even when it is empty), a folder always before what is in it.
#[derive(Debug, Default)]
struct Left {
    files: Vec<String>,
    folders: Vec<String>,
    /// The places of the changes whose bytes are in a staged copy alone, each once.
    only_copies: Vec<String>,
    /// Every staged copy of the waiting changes, the newest of a file first.
    staged: Vec<StagedCopy>,
}

impl Left {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.folders.is_empty() && self.only_copies.is_empty()
    }

    /// What the person answers for: the files in the folder, then the changes that have only their staged copy.
    fn asked_about(&self) -> Vec<String> {
        self.files.iter().chain(&self.only_copies).cloned().collect()
    }
}

/// A staged copy that is on this PC, and the place in the folder of its item (no `/` in front).
#[derive(Debug)]
struct StagedCopy {
    place: String,
    staged: PathBuf,
}

/// See [`Left`]. Only reads, in name order. A link is never followed, and a folder that cannot be listed holds nothing
/// this could copy: both are left for the removal to refuse. `first_only` stops at the first thing found (the
/// refusal only needs to know there is one).
fn left_by_a_person(
    db: &StateDb,
    sync_root: &Path,
    port: &dyn SyncRootPort,
    first_only: bool,
) -> Result<Left, DiscardRefused> {
    let mut left = Left::default();
    let mut folders = vec![String::new()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(item_at(sync_root, &folder)) {
            Ok(entries) => entries,
            Err(_) if folder.is_empty() => return Err(DiscardRefused::Unreadable),
            Err(_) => continue,
        };
        let mut items: Vec<(String, std::fs::FileType)> = entries
            .flatten()
            .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.file_type().ok()?)))
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, kind) in items {
            let path = if folder.is_empty() { name } else { format!("{folder}/{name}") };
            if kind.is_dir() {
                // The app's own folder for what others shared was not left by a person; what is in it is looked at.
                if !crate::shared_container::is_container(&path)
                    && db.get_file_by_disk_path(&path).map_err(|_| DiscardRefused::Unreadable)?.is_none()
                {
                    left.folders.push(path.clone());
                }
                folders.push(path);
            } else if kind.is_file() && port.left_by_a_person(sync_root, &path) {
                left.files.push(path);
            }
            if first_only && !left.is_empty() {
                return Ok(left);
            }
        }
    }
    Ok(left)
}

/// The previous account's files that keep B out, and the folders no row names: first the files of unknown content
/// that may hold bytes it never sent, in the database's order (`remove_the_previous_account`'s guarded check), then
/// what a person left ([`left_by_a_person`]), and the changes with only a staged copy. Other work of its refuses: that
/// needs its account.
fn in_the_way(
    identity: &'static EngineIdentity,
    db: &StateDb,
    sync_root: &Path,
    port: &dyn SyncRootPort,
) -> Result<Left, DiscardRefused> {
    let changes = match db.work_waiting_for_a_person().map_err(|_| DiscardRefused::Unreadable)? {
        None => Changes::default(),
        Some(_) => its_changes(identity, db, sync_root, port)?.ok_or(DiscardRefused::OtherWork)?,
    };
    let guarded = db.guarded_paths().map_err(|_| DiscardRefused::Unreadable)?;
    let mut files: Vec<String> = guarded
        .into_iter()
        .filter(|path| {
            // Task 2413: only an entry this row's own path reaches, never one behind a link.
            // The cheap looks first: this asks every file of the folder.
            crate::stored_path::path_under(sync_root, path).is_some_and(|own| {
                own.symlink_metadata().is_ok_and(|item| item.is_file())
                    && port.may_hold_bytes(sync_root, path)
                    && matches!(crate::name_alias::conflict_below(sync_root, &own), Ok(None))
            })
        })
        .collect();
    let listed = |files: &[String], path: &str| files.iter().any(|unsent| unsent.trim_start_matches('/') == path);
    for path in changes.files {
        if !listed(&files, &path) {
            files.push(path);
        }
    }
    let mut left = left_by_a_person(db, sync_root, port, false)?;
    left.files.retain(|path| !listed(&files, path));
    files.append(&mut left.files);
    let mut folders = left.folders;
    folders.extend(changes.folders);
    // A folder before what is in it (a prefix sorts first), each once: `take_out` removes them the deepest first.
    folders.sort();
    folders.dedup();
    let only_copies = only_in_staged(&changes.staged, &files);
    Ok(Left {
        files,
        folders,
        only_copies,
        staged: changes.staged,
    })
}

/// RC2-5: the items of the previous account's waiting work ([`StateDb::work_in_the_folder`]), by path under the
/// folder (`/` between names): the files there that may hold bytes, the folders there, and the paths with no item
/// (answered for, or never made: whatever is found there later was made since, `remove_synced_items`' `unasked`).
/// A file there with no bytes on this PC is a placeholder like any synced one: the removal proves and deletes it.
/// `staged`: the staged copies of the work that are on this PC; [`only_in_staged`] tells which hold bytes nothing else has.
#[derive(Debug, Default)]
struct Changes {
    files: Vec<String>,
    folders: Vec<String>,
    gone: Vec<String>,
    staged: Vec<StagedCopy>,
}

/// The staged copies of the previous account's waiting work that are on this PC, outside the sync folder. One that cannot
/// be looked at counts as there: the copy of it then fails, and with it the answer. Last the ones no queued change names
/// (an older change than any that waits). `None`: one is sealed with that account's key, so a copy of it would be nothing a
/// person can open, or no queued change names it and it has no name to ask by or cannot be read.
fn its_staged_copies(
    identity: &'static EngineIdentity,
    db: &StateDb,
    sync_root: &Path,
) -> Result<Option<Vec<StagedCopy>>, DiscardRefused> {
    let mut copies = Vec::new();
    for work in db.staged_work_in_the_folder().map_err(|_| DiscardRefused::Unreadable)? {
        let staged = PathBuf::from(work.staged);
        // In the folder: it is the item itself.
        if staged.starts_with(sync_root) || !crate::sign_out::waiting::staged_copy_exists(&staged) {
            continue;
        }
        if work.of_a_backup && !crate::is_disposable_cache_path(identity, &staged) {
            continue;
        }
        let metadata = work.metadata.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
        if metadata.is_some_and(|metadata| crate::engine_bridge::is_sealed_office(&metadata)) {
            return Ok(None);
        }
        let mut place = work.place.trim_start_matches('/').to_string();
        if place.is_empty() {
            place = kept_relative_path(None, &work.op_id, KeptRole::Newest).concat();
        }
        copies.push(StagedCopy { place, staged });
    }
    for (staged, source) in db.staged_without_a_change().map_err(|_| DiscardRefused::Unreadable)? {
        let staged = PathBuf::from(staged);
        if !crate::sign_out::waiting::staged_copy_exists(&staged) {
            continue;
        }
        let place = source.and_then(|source| place_of_source(Path::new(&source), &staged, sync_root));
        let Some(place) = place.filter(|_| !staged.starts_with(sync_root) && !may_be_sealed(&staged)) else {
            return Ok(None);
        };
        copies.push(StagedCopy { place, staged });
    }
    Ok(Some(copies))
}

/// The place in the folder of the file `source` that `staged` was copied from, its name alone when it was somewhere else.
/// `None`: it was no file with a name of its own (a save made in the app, another staged copy).
fn place_of_source(source: &Path, staged: &Path, sync_root: &Path) -> Option<String> {
    if !source.is_absolute() || source.parent() == staged.parent() {
        return None;
    }
    let place = source.strip_prefix(sync_root).ok().or_else(|| source.file_name().map(Path::new))?;
    let parts = place.components().map(|part| match part {
        std::path::Component::Normal(name) => name.to_str(),
        _ => None,
    });
    Some(parts.collect::<Option<Vec<_>>>()?.join("/")).filter(|place| !place.is_empty())
}

/// Whether a staged copy no change describes may be sealed with its account's key (core's recovery snapshot starts with
/// these bytes). One that cannot be read may be.
fn may_be_sealed(staged: &Path) -> bool {
    use std::io::Read;
    let mut start = Vec::new();
    let read = std::fs::File::open(staged).and_then(|file| file.take(4).read_to_end(&mut start));
    read.is_err() || start == b"BBSN"
}

/// The places of `staged` where no file of `files` (those that hold bytes) is, each once.
fn only_in_staged(staged: &[StagedCopy], files: &[String]) -> Vec<String> {
    let mut told: HashSet<&str> = files.iter().map(|path| path.trim_start_matches('/')).collect();
    let alone = staged.iter().filter(|copy| told.insert(&copy.place));
    alone.map(|copy| copy.place.clone()).collect()
}

/// See [`Changes`]. `None` when other work of the previous account waits (that needs its account). Only reads.
fn its_changes(
    identity: &'static EngineIdentity,
    db: &StateDb,
    sync_root: &Path,
    port: &dyn SyncRootPort,
) -> Result<Option<Changes>, DiscardRefused> {
    let Some(items) = db.work_in_the_folder().map_err(|_| DiscardRefused::Unreadable)? else {
        return Ok(None);
    };
    let Some(staged) = its_staged_copies(identity, db, sync_root)? else {
        return Ok(None);
    };
    let mut changes = Changes {
        staged,
        ..Changes::default()
    };
    for path in items {
        let path = path.trim_start_matches('/').to_string();
        if path.is_empty() {
            continue;
        }
        // Task 2413: a path with no place on this PC has no item; one that goes through a link, or that cannot be told,
        // keeps the switch out like a link itself.
        let Some(place) = crate::stored_path::path_under(sync_root, &path) else {
            changes.gone.push(path);
            continue;
        };
        if !matches!(crate::name_alias::conflict_below(sync_root, &place), Ok(None)) {
            return Ok(None);
        }
        match place.symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => changes.gone.push(path),
            Err(_) => return Err(DiscardRefused::Unreadable),
            Ok(item) if item.is_dir() => changes.folders.push(path),
            Ok(item) if item.is_file() && port.may_hold_bytes(sync_root, &path) => changes.files.push(path),
            Ok(item) if item.is_file() => (),
            // A link or anything else is never followed nor copied: it keeps the switch out.
            Ok(_) => return Ok(None),
        }
    }
    Ok(Some(changes))
}

/// An original as it was when it was compared with its copy: its size and last write tell a save made since.
type Original<'a> = (&'a Path, (u64, std::time::SystemTime));

fn size_and_last_write(path: &Path) -> std::io::Result<(u64, std::time::SystemTime)> {
    let file = path.symlink_metadata()?;
    Ok((file.len(), file.modified()?))
}

/// The originals, when every one of them and its copy hold the same bytes. Comparing many or large files takes a while,
/// so all are looked at once more at the end: `None` also when one of them was saved meanwhile.
fn every_copy_holds_the_same<'a>(sources: &'a [PathBuf], copies: &[PathBuf]) -> Option<Vec<Original<'a>>> {
    if sources.len() != copies.len() {
        return None;
    }
    let mut originals = Vec::with_capacity(sources.len());
    for (source, copy) in sources.iter().zip(copies) {
        let before = size_and_last_write(source).ok()?;
        if !same_bytes(source, copy).unwrap_or(false) {
            return None;
        }
        originals.push((source.as_path(), before));
    }
    let unchanged = |(source, before): &Original| size_and_last_write(source).is_ok_and(|now| now == *before);
    originals.iter().all(unchanged).then_some(originals)
}

/// Each original out of the sync folder (its copy was proven first), then each folder no row names that this
/// emptied, the deepest first: `remove_dir` takes only an empty one, so a folder still holding anything stays. Right
/// before it goes each original is looked at again: one saved since stays, with every one after it.
fn take_out(sync_root: &Path, originals: &[Original], folders: &[String]) -> Result<(), DiscardRefused> {
    let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    for (source, before) in originals {
        match size_and_last_write(source) {
            Ok(now) if now == *before => (),
            Err(e) if gone(&e) => continue,
            _ => return Err(DiscardRefused::KeepFailed),
        }
        match std::fs::remove_file(source) {
            Ok(()) => (),
            Err(e) if gone(&e) => (),
            Err(_) => return Err(DiscardRefused::KeepFailed),
        }
    }
    for folder in folders.iter().rev() {
        let _ = std::fs::remove_dir(item_at(sync_root, folder));
    }
    Ok(())
}

/// dc-RC-b: the name of the folder the previous account's files move to: whose they are (its address, without the
/// characters a file name cannot hold; "the previous account" when none is recorded, never an id) and the day.
fn aside_folder_name(previous: &Identity, on: chrono::NaiveDate) -> String {
    let address: String = previous
        .email
        .as_deref()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c))
        .take(100)
        .collect();
    let address = address.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let whose = if address.is_empty() { "the previous account" } else { address };
    format!("{ASIDE_FOLDER_START}{whose} ({})", on.format("%Y-%m-%d"))
}

/// dc-RC-b: a new folder `name` beside the sync folder (`name (2)` when taken: never into a folder that is there),
/// holding a copy of each file of `left` at its own path, and each folder no row names. The folder and the copies,
/// in `left.files`' order. A failure removes the half-made folder; the sync folder is only read.
fn copy_aside(sync_root: &Path, name: &str, left: &Left) -> Result<(PathBuf, Vec<PathBuf>), &'static str> {
    use std::path::Component;
    let inside = |path: &str| {
        let parts = &mut Path::new(path.trim_start_matches('/')).components();
        parts.all(|part| matches!(part, Component::Normal(_)))
    };
    if !left.files.iter().chain(&left.folders).all(|path| inside(path)) {
        return Err("a path leaves the sync folder");
    }
    let beside = sync_root.parent().ok_or("the sync folder has no folder beside it")?;
    let mut n = 1;
    let aside = loop {
        let candidate = beside.join(if n == 1 { name.to_string() } else { format!("{name} ({n})") });
        match std::fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(_) => return Err("the folder beside the sync folder could not be made"),
        }
    };
    let copy_all = || -> std::io::Result<Vec<PathBuf>> {
        for folder in &left.folders {
            std::fs::create_dir_all(item_at(&aside, folder))?;
        }
        let mut copies = Vec::with_capacity(left.files.len());
        for path in &left.files {
            let to = item_at(&aside, path);
            let (Some(directory), Some(file)) = (to.parent(), to.file_name().and_then(|file| file.to_str())) else {
                return Err(std::io::ErrorKind::InvalidInput.into());
            };
            std::fs::create_dir_all(directory)?;
            copies.push(copy_new(&item_at(sync_root, path), directory, file)?);
        }
        Ok(copies)
    };
    match copy_all() {
        Ok(copies) => Ok((aside, copies)),
        Err(_) => {
            let _ = std::fs::remove_dir_all(&aside);
            Err("a copy could not be made")
        }
    }
}

/// Every staged copy of `left` whose bytes are in none of the `copies` just made (of `left.files`, in their order) goes
/// into the new folder `into` as well, at its item's own path: `name (2)` beside a copy of what was in the folder, and an
/// older save (than another staged copy, or than what was in the folder) with "earlier save" in its name. How many were
/// made. `Err`: one could not be read or copied; the caller removes the folder, and every staged copy is where it was.
fn keep_staged_too(into: &Path, left: &Left, copies: &[PathBuf]) -> Result<usize, &'static str> {
    const NOT_KEPT: &str = "a staged copy could not be kept";
    let mut made: HashMap<&str, Vec<PathBuf>> = HashMap::new();
    for (path, copy) in left.files.iter().zip(copies) {
        made.entry(path.trim_start_matches('/')).or_default().push(copy.clone());
    }
    let mut saves: HashMap<&str, u32> = HashMap::new();
    let mut kept = 0;
    for copy in &left.staged {
        let there = made.entry(&copy.place).or_default();
        // The first one: saved before what was in the folder (a copy has the time of its file), it is an earlier save.
        let save = saves.entry(&copy.place).or_insert_with(|| {
            let saved = |path: &Path| path.metadata().and_then(|file| file.modified()).ok();
            u32::from(there.first().is_some_and(|newer| {
                matches!((saved(&copy.staged), saved(newer)), (Some(this), Some(newer)) if this < newer)
            }))
        });
        let role = if *save == 0 { KeptRole::Newest } else { KeptRole::EarlierSave(*save) };
        *save += 1;
        let mut has_it = false;
        for one in there.iter() {
            has_it = has_it || same_bytes(&copy.staged, one).map_err(|_| NOT_KEPT)?;
        }
        if has_it {
            continue;
        }
        let mut path = kept_relative_path(Some(&copy.place), "", role);
        if cfg!(windows) {
            for part in &mut path {
                *part = crate::app::owned_state::parked_exit_api::part_windows_takes(part);
            }
        }
        let name = path.pop().ok_or(NOT_KEPT)?;
        let folder = path.iter().fold(into.to_path_buf(), |at, part| at.join(part));
        let folder = if std::fs::create_dir_all(&folder).is_ok() { folder } else { into.to_path_buf() };
        let new = copy_new(&copy.staged, &folder, &name).map_err(|_| NOT_KEPT)?;
        if !same_bytes(&copy.staged, &new).unwrap_or(false) {
            return Err(NOT_KEPT);
        }
        there.push(new);
        kept += 1;
    }
    Ok(kept)
}

/// `source` copied into a file made new in `directory` (`create_new`; `name (2)` when `file` is taken), flushed,
/// with the source's modified time when the OS takes it. A copy that fails leaves no file.
pub(super) fn copy_new(source: &Path, directory: &Path, file: &str) -> std::io::Result<PathBuf> {
    use crate::sign_out::kept_names::with_suffix;
    let mut n = 1;
    loop {
        let name = if n == 1 { file.to_string() } else { with_suffix(file, &format!(" ({n})")) };
        let destination = directory.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&destination) {
            Ok(mut to) => {
                let copied = std::fs::File::open(source).and_then(|mut from| {
                    std::io::copy(&mut from, &mut to)?;
                    if let Ok(modified) = from.metadata().and_then(|item| item.modified()) {
                        let _ = to.set_modified(modified);
                    }
                    to.sync_all()
                });
                if let Err(error) = copied {
                    drop(to);
                    let _ = std::fs::remove_file(&destination);
                    return Err(error);
                }
                return Ok(destination);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

fn item_at(sync_root: &Path, path: &str) -> PathBuf {
    sync_root.join(path.trim_start_matches('/'))
}

/// Whether two files hold the same bytes, read in pieces.
pub(super) fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let (mut a, mut b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

/// The 1887 keep step (macOS: `KeptWriter`, an APFS clone, never over a name): one new event folder under `root`,
/// each file at its folder path inside it, every directory flushed. A failure removes the half-made folder.
#[cfg(target_os = "macos")]
fn keep_copies(root: &Path, paths: &[String], sources: &[PathBuf]) -> Result<(PathBuf, Vec<PathBuf>), &'static str> {
    use crate::sign_out::kept_names::{KeptRole, event_folder_name, kept_relative_path};
    use crate::sign_out::kept_writer::{KeptWriter, SystemClone};
    let clone = SystemClone;
    let mut writer = KeptWriter::create(root, &event_folder_name(chrono::Local::now()), &clone)
        .map_err(|_| "the kept folder could not be made")?;
    let mut copies = Vec::with_capacity(paths.len());
    for (path, source) in paths.iter().zip(sources) {
        match writer.keep(&kept_relative_path(Some(path), "unsent", KeptRole::Newest), source) {
            Ok(copy) => copies.push(copy),
            Err(_) => {
                writer.abandon();
                return Err("a copy could not be made");
            }
        }
    }
    let folder = writer.finish().map_err(|_| "the kept folder could not be flushed")?;
    Ok((folder.path, copies))
}

/// The same step where `KeptWriter` (macOS only) is not built: 1887's folder and names, every file made new
/// (`create_new`, `name (2)` when taken), flushed. Untested on Windows.
#[cfg(not(target_os = "macos"))]
fn keep_copies(root: &Path, paths: &[String], sources: &[PathBuf]) -> Result<(PathBuf, Vec<PathBuf>), &'static str> {
    use crate::sign_out::kept_names::{KeptRole, event_folder_name, kept_relative_path};
    use std::io::ErrorKind;
    std::fs::create_dir_all(root).map_err(|_| "the kept folder could not be made")?;
    let name = event_folder_name(chrono::Local::now());
    let mut n = 1;
    let event = loop {
        let candidate = root.join(if n == 1 { name.clone() } else { format!("{name} ({n})") });
        match std::fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => n += 1,
            Err(_) => return Err("the kept folder could not be made"),
        }
    };
    let copy_one = |path: &str, source: &Path| -> std::io::Result<PathBuf> {
        let components = kept_relative_path(Some(path), "unsent", KeptRole::Newest);
        let (file, dirs) = components.split_last().expect("never empty");
        let directory = dirs.iter().fold(event.clone(), |at, part| at.join(part));
        std::fs::create_dir_all(&directory)?;
        copy_new(source, &directory, file)
    };
    let mut copies = Vec::with_capacity(paths.len());
    for (path, source) in paths.iter().zip(sources) {
        match copy_one(path, source) {
            Ok(copy) => copies.push(copy),
            Err(_) => {
                let _ = std::fs::remove_dir_all(&event);
                return Err("a copy could not be made");
            }
        }
    }
    Ok((event, copies))
}

/// The file beside state.db that lists the parked accounts' server user ids, one per line.
pub const PARKED_INDEX: &str = "accounts-on-this-pc";

/// One account signed in on this PC, as the switcher lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountOnThisPc {
    pub user_id: String,
    /// As its sign-in stored it; `None` when the store has none.
    pub email: Option<String>,
    /// The account whose session is the install slot's now.
    pub current: bool,
}

/// Why a switch, an "Add another account" or a sign-out of a parked account was not done. Only [`Self::StoreHalfway`]
/// comes after something was removed or moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchRefused {
    /// No such account is signed in on this PC (or its parked session is gone).
    NotOnThisPc,
    /// An open document has edits no save has landed: save or discard first (as a sign-out refuses).
    UnsavedEdits,
    /// The engine's end was not confirmed; nothing was moved.
    EngineStillRunning,
    /// The current session has no server user id yet, so it has no slot to wait in.
    CurrentUnknown,
    /// The credential store refused; what was there stays.
    Store,
    /// The credential store stopped answering part way: something was removed or moved, and the next start finishes it.
    StoreHalfway,
}

impl SwitchRefused {
    /// The refusal's name for a log line, in words the log writes as they are.
    // words for the log
    pub fn kind(self) -> &'static str {
        match self {
            Self::NotOnThisPc => "not on this pc",
            Self::UnsavedEdits => "unsaved edits",
            Self::EngineStillRunning => "engine still running",
            Self::CurrentUnknown => "current unknown",
            Self::Store => "store",
            Self::StoreHalfway => "store unfinished",
        }
    }

    /// One line a person reads.
    pub fn words(self) -> &'static str {
        match self {
            Self::NotOnThisPc => concat!("That account is no longer signed in on ", device_word!(), ". Sign in to it again."),
            Self::UnsavedEdits => "A document has changes that are not saved. Save or close it first.",
            Self::EngineStillRunning => "Beebeeb could not stop syncing in time. Try again in a moment.",
            Self::CurrentUnknown => "Beebeeb is still checking this account. Try again in a moment.",
            Self::Store => concat!("Beebeeb could not reach ", device_word!(), "'s credential store. Nothing was changed."),
            Self::StoreHalfway => concat!("Beebeeb could not finish this, because ", device_word!(), "'s credential store did not answer. Quit and reopen Beebeeb, then try again."),
        }
    }
}

/// The credential-store slot a parked session waits in. Server user ids only (the R4 slot name's rule): an id that is
/// not one has no slot.
pub fn parked_slot_name(user_id: &str) -> Option<String> {
    let kept = crate::app::credential_stores::account_key_slot_name(user_id).ok()?;
    Some(kept.replacen("account-key-", "parked-session-", 1))
}

impl<C: CredentialStores> Engine<C> {
    /// Every account signed in on this PC: the current one first (when there is one), then the parked ones in the
    /// order they were parked. Reads the credential store; no network.
    pub fn accounts_on_this_pc(&self) -> Vec<AccountOnThisPc> {
        let vault = self.vault();
        let current = vault
            .session_token()
            .ok()
            .flatten()
            .and_then(|_| vault.session_owner().ok().flatten().or_else(|| self.user_id()));
        let mut out = Vec::new();
        if let Some(user_id) = current.clone() {
            let email = vault.account_email().ok().flatten().or_else(|| self.account_email());
            out.push(AccountOnThisPc { user_id, email, current: true });
        }
        for user_id in self.parked_ids() {
            if current.as_deref() == Some(user_id.as_str()) {
                continue;
            }
            let Some(store) = self.parked_store(&user_id) else { continue };
            if !matches!(store.load_session_token(), Ok(Some(_))) {
                continue;
            }
            let email = store.load_account_email().ok().flatten();
            out.push(AccountOnThisPc { user_id, email, current: false });
        }
        out
    }

    /// "Add another account": the current session waits in its slot (its key in its R4 slot), and the window shows
    /// the sign-in. Nothing of the current account is forgotten.
    pub fn add_another_account(&self) -> Result<(), SwitchRefused> {
        let result = self.runtime.block_on(async {
            let _step = self.session_ending_step().await;
            self.leave_current_session().await
        });
        if let Err(why) = result {
            tracing::warn!(kind = why.kind(), "account switch: another account was not added");
        }
        self.publish();
        result
    }

    /// Switch to `user_id`, an account signed in on this PC: the current session is parked, the target's comes back
    /// with its own key (no twelve words). The gate the window shows next. The caller starts sync afterwards (the
    /// start clears the previous account's local data; an unsent file of it is offered "Discard and switch").
    pub fn switch_account(&self, user_id: &str) -> Result<GateState, SwitchRefused> {
        self.switch_to_parked(user_id).inspect_err(|why| {
            tracing::warn!(kind = why.kind(), "account switch: refused");
        })
    }

    fn switch_to_parked(&self, user_id: &str) -> Result<GateState, SwitchRefused> {
        let target = self.parked_store(user_id).ok_or(SwitchRefused::NotOnThisPc)?;
        if !matches!(target.load_session_token(), Ok(Some(_))) {
            return Err(SwitchRefused::NotOnThisPc);
        }
        let current = self.vault().session_owner().ok().flatten();
        if current.as_deref() == Some(user_id.trim()) {
            return Ok(self.gate());
        }
        let moved = self.runtime.block_on(async {
            let _step = self.session_ending_step().await;
            self.leave_current_session().await?;
            // The account in use has left by now.
            self.take_parked_session(user_id)
                .map_err(|why| if why == SwitchRefused::Store { SwitchRefused::StoreHalfway } else { why })
        });
        if let Err(why) = moved {
            self.publish();
            return Err(why);
        }
        tracing::info!("account switch: another account signed in on this PC is the current one");
        Ok(self.restore())
    }

    /// Sign out of `user_id` while it is parked: its server session ends (best effort, owed until it does), and its
    /// parked session and its key slot are forgotten. The current account and every other one stay as they are.
    /// The current account signs out through the plain sign-out.
    ///
    /// The session token goes first, and nothing else is touched while it cannot be removed: the account then still
    /// waits with its key and its session. Once the token is gone the account is signed out, also when the store kept
    /// something else of it: that is noted, and the next start removes it (`unfinished_sign_out`).
    pub fn sign_out_parked_account(&self, user_id: &str) -> Result<(), SwitchRefused> {
        let user_id = user_id.trim();
        let store = self.parked_store(user_id).ok_or(SwitchRefused::NotOnThisPc)?;
        let token = store.load_session_token().map_err(|_| SwitchRefused::Store)?;
        // Noted before anything is removed, so the next start finishes a sign-out that stopped part way. While the token is
        // still there, the next start only drops the note.
        let noted = self.note_account_to_forget(user_id);
        // The token first and alone: while it is there the account still waits, and then it keeps its key and its session.
        let removed = store.delete_session_token();
        let gone = match store.load_session_token() {
            Ok(Some(_)) => {
                self.drop_account_to_forget(user_id);
                return Err(SwitchRefused::Store);
            }
            Ok(None) => true,
            Err(_) => removed.is_ok(),
        };
        // Also when the store no longer says whether the token is gone: one that left the slot could not be ended later.
        if let Some(token) = token {
            // Recorded as owed before this returns; the server is asked by a task of its own (task 1886).
            self.runtime.block_on(async {
                super::session_revoke::revoke_detached(
                    self.client.clone(),
                    self.config.api_base.clone(),
                    token.expose_for_request().to_string(),
                    self.owed.clone(),
                );
            });
        }
        if !gone {
            // The key and the lock settings stay: the next start takes them when the token is gone, else drops the note.
            self.publish();
            return Err(SwitchRefused::StoreHalfway);
        }
        let cleared = clear_parked(&store);
        let forgotten = self.vault().forget_account_key(user_id);
        let kept_something = cleared.is_err() || forgotten.is_err();
        if kept_something && !(noted || self.note_account_to_forget(user_id)) {
            self.publish();
            return Err(SwitchRefused::StoreHalfway);
        }
        self.unlist_parked(user_id);
        self.forget_kept_marks_of(user_id);
        self.wipe_office_recovery_aside(user_id);
        if kept_something {
            tracing::warn!(
                "account switch: the credential store kept something of a signed-out account; the next start removes it"
            );
        } else {
            self.drop_account_to_forget(user_id);
            tracing::info!("account switch: an account signed in on this PC was signed out");
        }
        self.publish();
        Ok(())
    }

    /// The "Available offline" marks a switch saved for `user_id` go: it does not come back to them.
    fn forget_kept_marks_of(&self, user_id: &str) {
        let path = crate::state_paths::state_db_path_from_state_dir(&self.config.state_dir);
        if path.exists() && StateDb::open_for_save(&path).and_then(|db| db.forget_kept_marks(user_id)).is_err() {
            tracing::warn!("account switch: the saved Available offline marks of a signed-out account stay");
        }
    }

    /// The current session out of the install slot and memory, kept whole in its parked slot; its key kept in its R4
    /// slot. Under the session step. A refusal leaves the install slot as it was, except `StoreHalfway`: the session
    /// was already leaving it.
    async fn leave_current_session(&self) -> Result<(), SwitchRefused> {
        if self.office_unsaved_count() > 0 {
            return Err(SwitchRefused::UnsavedEdits);
        }
        let mut vault = self.vault();
        let token = vault.session_token().map_err(|_| SwitchRefused::Store)?;
        let Some(token) = token else { return Ok(()) };
        let user_id = vault
            .session_owner()
            .map_err(|_| SwitchRefused::Store)?
            .or_else(|| self.user_id())
            .ok_or(SwitchRefused::CurrentUnknown)?;
        let parked = self.parked_store(&user_id).ok_or(SwitchRefused::CurrentUnknown)?;
        let _ = self.stop_proofs().await;
        if super::unfinished_sign_out::a_task_may_hold_the_keys(&self.acct, self.stop_holding_step().await) {
            return Err(SwitchRefused::EngineStillRunning);
        }
        // The stop takes a while and the window works on: what was typed meanwhile refuses it too. Sync stopped; the
        // host starts it again.
        if self.office_unsaved_count() > 0 {
            return Err(SwitchRefused::UnsavedEdits);
        }
        keep_key_in_its_slot(&vault, &user_id)?;
        park(&vault, &parked, &token, &user_id).inspect_err(|_| {
            let _ = clear_parked(&parked);
        })?;
        self.list_parked(&user_id).map_err(|_| SwitchRefused::Store)?;
        // The unsaved work this account kept waits for it; the wipe below has only what an editor wrote since.
        self.set_office_recovery_aside(&user_id).map_err(|_| SwitchRefused::Store)?;
        // What is the session's in memory and on disk goes as a sign-out's does; its key, slots and server session stay.
        self.office_before_session_end(super::office_session_end::SessionEnding::SignOut);
        self.wipe_office_recovery_at_session_end();
        self.end_office_scratch_at_session_end();
        self.wipe_thumb_cache_at_session_end();
        self.wipe_preview_store_at_session_end();
        crate::purge_macos_hydrate_cache(self.identity, "account-switch");
        self.forget_session(SessionTransition::SignOut);
        let cleared = vault
            .clear_session_token()
            .and_then(|()| self.stores.for_account(self.identity, &self.config.account_id).delete_account_email())
            .and_then(|()| vault.clear_lock_entries())
            .and_then(|()| self.empty_the_working_key_slot(&mut vault, &user_id));
        if let Ok(mut email) = self.acct.auth_email.lock() {
            *email = None;
        }
        if let Ok(mut profile) = self.acct.cached_profile.lock() {
            *profile = None;
        }
        self.remember_session_user_id(None);
        self.acct.auth_health.note_result(None);
        self.set_auth_present(false);
        cleared.map_err(|_| SwitchRefused::StoreHalfway)
    }

    /// The working key still tagged `user_id`'s goes from the install slot once its kept copy reads back. A key left
    /// there with no token is what the next start takes for a sign-out cut short and deletes, kept copy included.
    /// `bind_session_owner` on the way back restores it from the kept slot.
    fn empty_the_working_key_slot(&self, vault: &mut AuthVault<C::Store>, user_id: &str) -> crate::keychain::AuthResult<()> {
        let its = vault.vault_key_owner()?.is_some_and(|tag| crate::signin::key_owner::tag_is_account(&tag, user_id));
        let kept = self.stores.for_account(self.identity, &self.config.account_id).load_account_key(user_id)?.is_some();
        if its && kept {
            vault.delete_vault_key_and_owner()?;
        }
        Ok(())
    }

    /// `user_id`'s parked session into the install slot: token, email, lock entries, then its owner, which makes its
    /// kept key the working key (R4). The parked copy goes only once the install slot holds it.
    fn take_parked_session(&self, user_id: &str) -> Result<(), SwitchRefused> {
        let user_id = user_id.trim();
        let parked = self.parked_store(user_id).ok_or(SwitchRefused::NotOnThisPc)?;
        let token = parked
            .load_session_token()
            .map_err(|_| SwitchRefused::Store)?
            .ok_or(SwitchRefused::NotOnThisPc)?;
        let vault = self.vault();
        vault.install_session(token.clone()).map_err(|_| SwitchRefused::Store)?;
        if let Some(email) = parked.load_account_email().ok().flatten() {
            vault.store_account_email(&email).map_err(|_| SwitchRefused::Store)?;
        }
        vault.clear_lock_entries().map_err(|_| SwitchRefused::Store)?;
        for flag in LockFlag::ALL {
            if let Some(bytes) = parked.load_lock_flag(flag).map_err(|_| SwitchRefused::Store)? {
                vault.set_lock_entry(flag, &bytes).map_err(|_| SwitchRefused::Store)?;
            }
        }
        vault.bind_session_owner(user_id).map_err(|_| SwitchRefused::Store)?;
        if !matches!(vault.session_token(), Ok(Some(stored)) if stored == token) {
            return Err(SwitchRefused::Store);
        }
        if clear_parked(&parked).is_err() {
            tracing::warn!("account switch: a parked session copy stays (the next switch writes over it)");
        }
        self.unlist_parked(user_id);
        Ok(())
    }

    pub(super) fn parked_store(&self, user_id: &str) -> Option<C::Store> {
        Some(self.stores.for_account(self.identity, &parked_slot_name(user_id)?))
    }

    fn parked_index(&self) -> PathBuf {
        self.config.state_dir.join(PARKED_INDEX)
    }

    pub(super) fn parked_ids(&self) -> Vec<String> {
        std::fs::read_to_string(self.parked_index())
            .map(|text| text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
            .unwrap_or_default()
    }

    fn write_parked_ids(&self, ids: &[String]) -> std::io::Result<()> {
        let path = self.parked_index();
        let temporary = path.with_extension("new");
        let mut text = ids.join("\n");
        text.push('\n');
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&temporary, &path)
    }

    fn list_parked(&self, user_id: &str) -> std::io::Result<()> {
        let mut ids = self.parked_ids();
        if ids.iter().any(|id| id == user_id) {
            return Ok(());
        }
        ids.push(user_id.to_string());
        self.write_parked_ids(&ids)
    }

    fn unlist_parked(&self, user_id: &str) {
        let mut ids = self.parked_ids();
        let before = ids.len();
        ids.retain(|id| id != user_id);
        if ids.len() != before && self.write_parked_ids(&ids).is_err() {
            tracing::warn!("account switch: the list of accounts on this PC was not updated");
        }
    }
}

/// R4: the working key, when it is `user_id`'s, is in that account's slot (written and read back) before its session
/// leaves the install slot. A working key of another or unknown owner, or none (a closed vault never read it), is left
/// alone: that account then unlocks as it did before.
fn keep_key_in_its_slot<S: AuthSecretStore>(vault: &AuthVault<S>, user_id: &str) -> Result<(), SwitchRefused> {
    let its = vault
        .vault_key_owner()
        .map_err(|_| SwitchRefused::Store)?
        .is_some_and(|tag| crate::signin::key_owner::tag_is_account(&tag, user_id));
    if !its || !vault.has_vault_key().unwrap_or(false) {
        return Ok(());
    }
    vault.bind_vault_key_owner(user_id).map_err(|_| SwitchRefused::Store)?;
    Ok(())
}

/// The install slot's session into `parked`, read back.
fn park<S: AuthSecretStore, P: AuthSecretStore>(
    vault: &AuthVault<S>,
    parked: &P,
    token: &crate::keychain::SessionToken,
    user_id: &str,
) -> Result<(), SwitchRefused> {
    let store = |r: crate::keychain::AuthResult<()>| r.map_err(|_| SwitchRefused::Store);
    store(parked.save_session_token(token))?;
    store(parked.save_session_owner(user_id))?;
    if let Some(email) = vault.account_email().map_err(|_| SwitchRefused::Store)? {
        store(parked.save_account_email(&email))?;
    }
    for flag in LockFlag::ALL {
        match vault.lock_entry(flag).map_err(|_| SwitchRefused::Store)? {
            Some(bytes) => store(parked.save_lock_flag(flag, &bytes))?,
            None => store(parked.delete_lock_flag(flag))?,
        }
    }
    match parked.load_session_token() {
        Ok(Some(kept)) if &kept == token => Ok(()),
        _ => Err(SwitchRefused::Store),
    }
}

/// Every item of a parked slot; every removal is tried. The session token goes first: as long as it is there the account
/// waits in the list, and then it keeps its lock settings too.
pub(super) fn clear_parked<P: AuthSecretStore>(parked: &P) -> crate::keychain::AuthResult<()> {
    let token = parked.delete_session_token();
    #[allow(clippy::manual_try_fold)] // every removal must be tried, so the first error must not stop the loop
    let flags = LockFlag::ALL
        .into_iter()
        .fold(Ok(()), |done, flag| done.and(parked.delete_lock_flag(flag)));
    token
        .and(parked.delete_session_owner())
        .and(parked.delete_account_email())
        .and(flags)
}

#[cfg(test)]
#[path = "account_switch_switcher_tests.rs"]
mod switcher_tests;

/// RC3-1 (b), rc3/f2: "Discard and switch" made its copy and then ended with `discard and switch: nothing was
/// removed` (the file still in the folder, the dialog back). The step between the copy and the removal is the kept
/// folder's record, a write that must survive a power loss: it has to work on the OS this runs on.
#[cfg(test)]
mod kept_folder_record_tests {
    use super::*;

    #[test]
    fn account_switch_rc3_the_kept_folder_is_recorded_on_this_os() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.toml");
        let recorded = DesktopConfig::update_at_durable_with(
            &path,
            |config| {
                config.kept_unsent_folder = Some("Changes not sent".to_string());
                (true, ())
            },
            &KeptRecordFs,
        );
        assert_eq!(recorded, Ok(()), "discard and switch: nothing was removed (the record of the kept folder)");
        let read = DesktopConfig::load_from(&path).unwrap();
        assert_eq!(read.kept_unsent_folder.as_deref(), Some("Changes not sent"));
    }
}

#[cfg(test)]
mod keep_aside_name_tests {
    use super::*;

    #[test]
    fn the_folder_is_named_for_the_account_and_the_day_and_never_for_an_id() {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 22).unwrap();
        let a = Identity::new(Some("user-rc-b"), Some("a.person@example.eu"));
        assert_eq!(aside_folder_name(&a, day), "Beebeeb files from a.person@example.eu (2026-11-22)");
        let odd = Identity::new(Some("user-rc-b"), Some("a/b\\c:d*e?\"f<g>h|@example.eu. "));
        assert_eq!(aside_folder_name(&odd, day), "Beebeeb files from abcdefgh@example.eu (2026-11-22)");
        let unnamed = Identity::new(Some("user-rc-b"), None);
        assert_eq!(aside_folder_name(&unnamed, day), "Beebeeb files from the previous account (2026-11-22)");
    }
}

#[cfg(test)]
mod discard_ask_tests {
    use super::*;

    #[test]
    fn the_confirmation_names_at_most_five_and_counts_every_file() {
        let paths: Vec<String> = (1..=7).map(|n| format!("/dir/sub/file {n}.txt")).collect();
        let ask = DiscardAsk::of(paths);
        assert_eq!(ask.files, 7);
        assert_eq!(ask.names, (1..=5).map(|n| format!("file {n}.txt")).collect::<Vec<_>>());
        assert_eq!(ask.more(), 2);
        let few = DiscardAsk::of(vec!["a.txt".into(), "b/c.txt".into()]);
        assert_eq!((few.files, few.names.clone(), few.more()), (2, vec!["a.txt".into(), "c.txt".into()], 0));
    }
}
