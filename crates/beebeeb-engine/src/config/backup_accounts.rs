//! S13: a folder backup belongs to the account that turned it on. One PC holds one settings file, so the switches of
//! the known folders and the answers about folders OneDrive moved are kept per account, under the account's owner tag
//! (`app::bindings::backup_folders::owner_tag`, a digest of its user id: never an email or an id in clear). A chosen
//! folder carries that tag itself (`ChosenFolder::owner`), and its `custom:<name>` switch stays in
//! `known_folder_backup`. Another account on the same PC reads none of it.
//!
//! A version from before this wrote the known folders' switches into `known_folder_backup` and the answers into
//! `known_folder_source`, without an owner. Nothing reads those as on, for anybody. The sync start gives them to the
//! account the local data is bound to, or puts them off when it is not certain that they are that account's
//! (`app::account_switch`). A folder put off that way is remembered in `backup_owner_unsure`, so the Backups page says
//! why it is off, until the account that reads it switches the folder itself.
//!
//! Going back: 0.8.25 reads only the two unowned lists and drops every key it does not know at its first save. So the
//! FILE carries both: the switches and answers of the account that syncs here (`backup_current`) stand in the unowned
//! lists too, and one entry of `known_folder_backup` ([`CARRY`]), which 0.8.25 keeps without reading it, holds what it
//! would drop. A read takes both out again, so nothing else sees them. After a save by 0.8.25 (no `backup_current`), what
//! that version left on stays on for its account, what it switched off is off, and the rest comes back from the carry.
//! 0.9.1 to 0.9.3 do not write `backup_current` either, and keep more: 0.9.3 the switches per account, all three the
//! chosen folders. What the version that wrote the file last keeps is newer than the carry, and stays as the file has it.
//!
//! Must not: hand an unowned or another account's switch or answer to a reader; write anything for an account whose
//! user id is not known.

use std::collections::BTreeMap;

use beebeeb_types::backup::Category;
use serde::{Deserialize, Serialize};

use super::settings::KnownFolderBackup;
use super::{DesktopConfig, KnownFolderSource};
use crate::account_binding::Identity;
use crate::app::bindings::backup_folders::{is_owners, owner_tag};
use crate::known_folder::known_folder_by_key;
use crate::state_db::StateDb;

/// One account's known-folder backups (`backup_accounts.<owner tag>`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountBackups {
    /// The known folders' keys this account switched on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<String>,
    /// LD-0113 Amendment 9: this account's answer for each known folder OneDrive moved.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub source: BTreeMap<String, KnownFolderSource>,
}

/// The one entry of `known_folder_backup` that is no folder: [`Carried`] as JSON behind this.
const CARRY: &str = "0.9:";

/// What 0.8.25 would drop from the file.
#[derive(Serialize, Deserialize)]
struct Carried {
    /// `backup_current`.
    current: String,
    accounts: BTreeMap<String, AccountBackups>,
    unsure: BTreeMap<String, Vec<String>>,
    chosen: Vec<crate::backup::sources::ChosenFolder>,
    /// `metered` was set by this version, where it means "wait on a metered network".
    #[serde(default)]
    metered: bool,
}

fn is_chosen_key(key: &str) -> bool {
    matches!(Category::from_key(key), Some(Category::Custom(_)))
}

impl DesktopConfig {
    /// The settings as the file holds them: with what 0.8.25 reads and keeps (the module's "Going back").
    pub(super) fn with_carried_backups(&self) -> Self {
        let mut file = self.clone();
        if file.backup_accounts.is_empty()
            && file.backup_owner_unsure.is_empty()
            && file.backup_chosen_folders.is_empty()
            && file.metered != Some(true)
        {
            return file;
        }
        let carried = Carried {
            current: file.backup_current.get_or_insert_default().clone(),
            accounts: file.backup_accounts.clone(),
            unsure: file.backup_owner_unsure.clone(),
            chosen: file.backup_chosen_folders.clone(),
            metered: file.metered == Some(true),
        };
        if let Some(account) = carried.accounts.get(&carried.current) {
            for key in &account.on {
                switch(&mut file.known_folder_backup, key, true);
            }
            for (key, choice) in &account.source {
                file.known_folder_source.entry(key.clone()).or_insert(*choice);
            }
        }
        if let Ok(json) = serde_json::to_string(&carried) {
            file.known_folder_backup.push(format!("{CARRY}{json}"));
        }
        file
    }

    /// The other way, right after a read; `raw` is the file as it is.
    pub(super) fn take_back_carried_backups(&mut self, raw: &toml::Table) {
        let held = |key: &str| raw.contains_key(key);
        // This version wrote the file last.
        let ours = held("backup_current");
        // 0.9.0 or later did: 0.8.25 drops this key when it saves.
        let native = held("native_setup_done");
        // One that keeps the switches per account did (0.9.3).
        let per_account = held("backup_accounts") || held("backup_owner_unsure");
        let carried = self
            .known_folder_backup
            .iter()
            .find_map(|entry| serde_json::from_str::<Carried>(entry.strip_prefix(CARRY)?).ok());
        self.known_folder_backup.retain(|entry| !entry.starts_with(CARRY));
        self.backup_current.take_if(|tag| tag.is_empty());
        // 0.8.0 to 0.8.5 wrote `metered = true` for "Sync on metered connections" on; later ones kept it unread.
        if !native && !carried.as_ref().is_some_and(|carried| carried.metered) {
            self.metered.take_if(|metered| *metered);
        }
        let Some(mut carried) = carried else {
            return;
        };
        let keys = &mut self.known_folder_backup;
        if per_account && !ours {
            // What stands in the unowned lists for 0.8.25 and the account has itself is that copy; the account's own
            // switch and answer hold. Anything else there has no owner yet, as ever.
            if let Some(account) = self.backup_accounts.get(&carried.current) {
                for key in &account.on {
                    switch(keys, key, false);
                }
                self.known_folder_source.retain(|key, _| !account.source.contains_key(key));
            }
            self.backup_current = Some(carried.current).filter(|tag| !tag.is_empty());
            return;
        }
        if let Some(account) = carried.accounts.get_mut(&carried.current) {
            // Off now: 0.8.25 switched it off. What it switched on beside them has no owner yet, as ever.
            account.on.retain(|key| switch(keys, key, false));
            for (key, choice) in &mut account.source {
                if let Some(now) = self.known_folder_source.remove(key) {
                    *choice = now;
                }
            }
        }
        if ours {
            return;
        }
        carried.accounts.retain(|_, account| *account != AccountBackups::default());
        self.backup_accounts = carried.accounts;
        self.backup_owner_unsure = carried.unsure;
        if !native && !held("backup_chosen_folders") {
            self.backup_chosen_folders = carried.chosen;
        }
        self.backup_current = Some(carried.current).filter(|tag| !tag.is_empty());
    }

    /// `owner` syncs on this PC: the file holds its switches where 0.8.25 reads them. Whether that is new.
    pub(crate) fn set_backup_current(&mut self, owner: &Identity) -> bool {
        let tag = owner_tag(owner);
        if tag.is_none() || self.backup_current == tag {
            return false;
        }
        self.backup_current = tag;
        true
    }

    fn account_backups(&self, owner: Option<&Identity>) -> Option<&AccountBackups> {
        self.backup_accounts.get(&owner.and_then(owner_tag)?)
    }

    /// The keys `owner` has switched on: its known folders, and the `custom:<name>` switches of its own chosen
    /// folders. No owner, or one whose user id is not known: none.
    pub fn backup_keys_for(&self, owner: Option<&Identity>) -> Vec<String> {
        let mut keys: Vec<String> = self
            .account_backups(owner)
            .map(|account| account.on.clone())
            .unwrap_or_default();
        keys.retain(|key| known_folder_by_key(key).is_some());
        for folder in self.backup_chosen_folders.iter().filter(|folder| is_owners(folder, owner)) {
            let key = folder.key();
            if self.known_folder_backup.contains(&key) && !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    }

    /// [`Self::backup_keys_for`] the account the local data in `db` is bound to: what the engine passes and watches.
    pub fn backup_keys_of(&self, db: &StateDb) -> Vec<String> {
        self.backup_keys_for(db.owner().ok().flatten().as_ref())
    }

    /// Whether `owner` has `key` switched on.
    pub fn backup_enabled_for(&self, owner: Option<&Identity>, key: &str) -> bool {
        self.backup_keys_for(owner).iter().any(|on| on == key)
    }

    /// `owner`'s answers about the known folders OneDrive moved.
    pub fn backup_sources_chosen_for(&self, owner: Option<&Identity>) -> BTreeMap<String, KnownFolderSource> {
        self.account_backups(owner)
            .map(|account| account.source.clone())
            .unwrap_or_default()
    }

    /// Switch `key` for `owner`; whether the settings changed. A known folder's switch is `owner`'s own, and nothing
    /// is written while its user id is not known. A `custom:<name>` switch belongs to the chosen folder's tag, which
    /// the caller has matched already; `owner` is not asked for it. Any other key: nothing. Does not persist.
    pub fn set_backup_for(&mut self, owner: Option<&Identity>, key: &str, backup: impl Into<KnownFolderBackup>) -> bool {
        let on = backup.into() == KnownFolderBackup::Enabled;
        if is_chosen_key(key) {
            return switch(&mut self.known_folder_backup, key, on);
        }
        let Some(tag) = owner.and_then(owner_tag) else {
            return false;
        };
        if known_folder_by_key(key).is_none() {
            return false;
        }
        // This account's own answer now: nothing is unsure for it any more.
        let mut changed = match self.backup_owner_unsure.get_mut(key) {
            Some(answered) => switch(answered, &tag, true),
            None => false,
        };
        let account = self.backup_accounts.entry(tag.clone()).or_default();
        changed |= switch(&mut account.on, key, on);
        if *account == AccountBackups::default() {
            self.backup_accounts.remove(&tag);
        }
        // Switched off by the person: an older version's switch of this folder, not yet given to an account, goes too.
        if !on {
            changed |= switch(&mut self.known_folder_backup, key, false);
        }
        changed
    }

    /// Keep `owner`'s answer for the known folder `key`; whether the settings changed. Nothing while its user id is
    /// not known. Does not persist.
    pub fn set_backup_source_for(&mut self, owner: &Identity, key: &str, choice: KnownFolderSource) -> bool {
        let Some(tag) = owner_tag(owner) else {
            return false;
        };
        let account = self.backup_accounts.entry(tag).or_default();
        account.source.insert(key.to_string(), choice) != Some(choice)
    }

    /// Whether an older version's switches or answers, which have no owner, are still in the file.
    pub(crate) fn has_unowned_backups(&self) -> bool {
        !self.known_folder_source.is_empty()
            || self
                .known_folder_backup
                .iter()
                .any(|key| known_folder_by_key(key).is_some())
    }

    /// Whether the known folder `key` was put off because nobody could tell whose switch it was, and `owner` has not
    /// switched it since.
    pub fn backup_owner_unsure_for(&self, owner: Option<&Identity>, key: &str) -> bool {
        self.backup_owner_unsure
            .get(key)
            .is_some_and(|answered| !owner.and_then(owner_tag).is_some_and(|tag| answered.contains(&tag)))
    }

    /// The older version's switches of the known folders in `unsure` go off, remembered as such, and its answers about
    /// those folders go. The keys that were on.
    pub(crate) fn put_off_unowned_backups(&mut self, unsure: &[&str]) -> Vec<String> {
        let mut put_off = Vec::new();
        for key in unsure {
            self.known_folder_source.remove(*key);
            if switch(&mut self.known_folder_backup, key, false) {
                self.backup_owner_unsure.entry(key.to_string()).or_default();
                put_off.push(key.to_string());
            }
        }
        put_off
    }

    /// An older version's switches and answers leave the unowned lists: to `owner` (joined with what it has; its own
    /// answer stays), or, with no owner, off for everybody and remembered as such. The `custom:<name>` switches stay
    /// where they are.
    pub(crate) fn settle_unowned_backups(&mut self, owner: Option<&Identity>) {
        let keys: Vec<String> = self
            .known_folder_backup
            .iter()
            .filter(|key| known_folder_by_key(key).is_some())
            .cloned()
            .collect();
        self.known_folder_backup.retain(|key| !keys.contains(key));
        let answers = std::mem::take(&mut self.known_folder_source);
        let Some(tag) = owner.and_then(owner_tag) else {
            for key in keys {
                self.backup_owner_unsure.entry(key).or_default();
            }
            return;
        };
        if keys.is_empty() && answers.is_empty() {
            return;
        }
        let account = self.backup_accounts.entry(tag).or_default();
        for key in keys {
            switch(&mut account.on, &key, true);
        }
        for (key, choice) in answers {
            account.source.entry(key).or_insert(choice);
        }
    }
}

/// Put `key` in `keys` or take it out; whether that changed anything. Never twice.
fn switch(keys: &mut Vec<String>, key: &str, on: bool) -> bool {
    let was = keys.iter().any(|have| have == key);
    if on && !was {
        keys.push(key.to_string());
    } else if !on {
        keys.retain(|have| have != key);
    }
    was != on
}
