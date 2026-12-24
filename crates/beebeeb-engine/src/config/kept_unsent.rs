//! Whose the folder is that a switch of account or a lost Beebeeb folder kept unsent files in. One PC holds one settings
//! file, so each account's folder is kept under its owner tag (`kept_unsent_of`), and only that account is shown it and
//! can dismiss it. `kept_unsent_folder` names the newest one, for the versions that know no other; one that stands in
//! that field alone was written by such a version, and nobody can say whose it is.

use super::DesktopConfig;
use crate::account_binding::Identity;
use crate::app::bindings::backup_folders::owner_tag;

impl DesktopConfig {
    /// `folder` holds unsent files of `owner`, or of nobody known. Does not persist.
    pub(crate) fn note_kept_unsent(&mut self, owner: Option<&Identity>, folder: String) {
        if let Some(tag) = owner.and_then(owner_tag) {
            self.kept_unsent_of.insert(tag, folder.clone());
        }
        self.kept_unsent_folder = Some(folder);
    }

    /// The folders `owner` is shown: its own (`true`), and one nobody can say the owner of (`false`).
    pub(crate) fn kept_unsent_for(&self, owner: &Identity) -> Vec<(String, bool)> {
        let own = owner_tag(owner).and_then(|tag| self.kept_unsent_of.get(&tag));
        let unowned = self
            .kept_unsent_folder
            .as_ref()
            .filter(|folder| !self.kept_unsent_of.values().any(|known| known == *folder));
        own.map(|folder| (folder.clone(), true))
            .into_iter()
            .chain(unowned.map(|folder| (folder.clone(), false)))
            .collect()
    }

    /// `owner` dismissed the line of `folder`; whether the settings changed. Only a folder it is shown. Does not persist.
    pub(crate) fn forget_kept_unsent(&mut self, owner: &Identity, folder: &str) -> bool {
        if !self.kept_unsent_for(owner).iter().any(|(shown, _)| shown == folder) {
            return false;
        }
        if let Some(tag) = owner_tag(owner)
            && self.kept_unsent_of.get(&tag).is_some_and(|own| own == folder)
        {
            self.kept_unsent_of.remove(&tag);
        }
        self.kept_unsent_folder.take_if(|newest| newest == folder);
        true
    }
}
