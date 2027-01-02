//! Whose the folder is that a switch of account or a lost Beebeeb folder kept unsent files in. One PC holds one settings
//! file, so each account's folder is kept under its owner tag (`kept_unsent_of`), and only that account is shown it and
//! can dismiss it. `kept_unsent_folder` names the newest one, for the versions that know no other; one that stands in
//! that field alone was written by such a version, and nobody can say whose it is. What "Keep the other" keeps has a list
//! of its own per account (`kept_copies_of`): each keep adds a folder, and none takes the place of another.

use super::DesktopConfig;
use crate::account_binding::Identity;
use crate::app::bindings::backup_folders::owner_tag;

/// How many folders of `kept_copies_of` are shown at a time, the newest first: a dismiss brings the next one up.
const SHOWN_AT_ONCE: usize = 5;

impl DesktopConfig {
    /// `folder` holds unsent files of `owner`, or of nobody known. Does not persist.
    pub(crate) fn note_kept_unsent(&mut self, owner: Option<&Identity>, folder: String) {
        if let Some(tag) = owner.and_then(owner_tag) {
            self.kept_unsent_of.insert(tag, folder.clone());
        }
        self.kept_unsent_folder = Some(folder);
    }

    /// `folder` holds what "Keep the other" kept for `owner`; whether it is in that account's list now (never for an owner
    /// without an id). Does not persist.
    pub(crate) fn note_kept_copy(&mut self, owner: &Identity, folder: String) -> bool {
        let Some(tag) = owner_tag(owner) else {
            return false;
        };
        let folders = self.kept_copies_of.entry(tag).or_default();
        if !folders.contains(&folder) {
            folders.push(folder);
        }
        true
    }

    /// The folders `owner` is shown: its own (`true`), what "Keep the other" kept for it (`true`, the newest
    /// [`SHOWN_AT_ONCE`]), and one nobody can say the owner of (`false`).
    pub(crate) fn kept_unsent_for(&self, owner: &Identity) -> Vec<(String, bool)> {
        let tag = owner_tag(owner);
        let own = tag.as_ref().and_then(|tag| self.kept_unsent_of.get(tag));
        let copies = tag.as_ref().and_then(|tag| self.kept_copies_of.get(tag));
        let unowned = self
            .kept_unsent_folder
            .as_ref()
            .filter(|folder| !self.kept_unsent_of.values().any(|known| known == *folder));
        own.into_iter()
            .chain(copies.into_iter().flatten().rev().take(SHOWN_AT_ONCE))
            .map(|folder| (folder.clone(), true))
            .chain(unowned.map(|folder| (folder.clone(), false)))
            .chain(self.folders_of_older_copies().into_iter().take(SHOWN_AT_ONCE).map(|folder| (folder, false)))
            .collect()
    }

    /// `owner` dismissed the line of `folder`; whether the settings changed. Only a folder it is shown. Does not persist.
    pub(crate) fn forget_kept_unsent(&mut self, owner: &Identity, folder: &str) -> bool {
        let a_copy = owner_tag(owner)
            .and_then(|tag| self.kept_copies_of.get(&tag))
            .is_some_and(|copies| copies.iter().any(|copy| copy == folder))
            || self.folders_of_older_copies().iter().any(|older| older == folder);
        if !a_copy && !self.kept_unsent_for(owner).iter().any(|(shown, _)| shown == folder) {
            return false;
        }
        if let Some(tag) = owner_tag(owner) {
            if self.kept_unsent_of.get(&tag).is_some_and(|own| own == folder) {
                self.kept_unsent_of.remove(&tag);
            }
            if let Some(copies) = self.kept_copies_of.get_mut(&tag) {
                copies.retain(|copy| copy != folder);
                if copies.is_empty() {
                    self.kept_copies_of.remove(&tag);
                }
            }
        }
        self.kept_unsent_folder.take_if(|newest| newest == folder);
        self.kept_conflict_copies.retain(|copy| event_folder_of(copy).as_deref() != Some(folder));
        true
    }

    /// A folder with what "Keep the other" kept that is `there` no more takes none of the places of the ones that are
    /// shown. For one read: does not persist.
    pub(crate) fn leave_out_gone_copies(&mut self, there: impl Fn(&str) -> bool) {
        self.kept_copies_of.values_mut().for_each(|folders| folders.retain(|folder| there(folder)));
        self.kept_conflict_copies.retain(|copy| event_folder_of(copy).is_some_and(|folder| there(&folder)));
    }

    /// The folders of `kept_conflict_copies`, the newest first.
    fn folders_of_older_copies(&self) -> Vec<String> {
        let mut folders: Vec<String> = Vec::new();
        for folder in self.kept_conflict_copies.iter().rev().filter_map(|copy| event_folder_of(copy)) {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
        folders
    }
}

/// The folder right under "Changes not sent" that `copy` is in.
fn event_folder_of(copy: &str) -> Option<String> {
    std::path::Path::new(copy)
        .ancestors()
        .filter(|at| {
            at.parent()
                .and_then(std::path::Path::file_name)
                .is_some_and(|name| name == crate::sign_out::kept_names::KEPT_FOLDER_NAME)
        })
        .last()
        .map(|at| at.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anna() -> Identity {
        Identity::new(Some("user-anna"), Some("anna@example.eu"))
    }

    fn ben() -> Identity {
        Identity::new(Some("user-ben"), Some("ben@example.eu"))
    }

    fn shown(config: &DesktopConfig, owner: &Identity) -> Vec<String> {
        let folders = config.kept_unsent_for(owner);
        assert!(folders.iter().all(|(_, own)| *own), "each is certainly this account's");
        folders.into_iter().map(|(folder, _)| folder).collect()
    }

    #[test]
    fn each_account_sees_its_own_kept_copies() {
        let mut config = DesktopConfig::default();
        assert!(config.note_kept_copy(&anna(), "a1".into()));
        assert!(config.note_kept_copy(&ben(), "b1".into()));
        assert!(config.note_kept_copy(&anna(), "a2".into()));
        assert!(config.note_kept_copy(&anna(), "a1".into()), "listed already");
        assert_eq!(shown(&config, &anna()), ["a2", "a1"], "the newest first, each once");
        assert_eq!(shown(&config, &ben()), ["b1"]);
    }

    /// What 0.8 kept on a Mac is listed by its folder, as nobody's, until it is dismissed.
    #[test]
    fn a_copy_of_an_older_version_is_listed_by_its_folder() {
        let older = |rest: &str| format!("/data/Changes not sent/{rest}");
        let mut config = DesktopConfig {
            kept_conflict_copies: vec![older("one/Plans/a.txt"), older("two/b.txt"), older("two/c.txt")],
            ..DesktopConfig::default()
        };
        assert_eq!(config.kept_unsent_for(&anna()), [(older("two"), false), (older("one"), false)]);
        assert!(config.forget_kept_unsent(&anna(), &older("two")));
        assert_eq!(config.kept_conflict_copies, [older("one/Plans/a.txt")]);
        config.leave_out_gone_copies(|_| false);
        assert!(config.kept_unsent_for(&anna()).is_empty());
    }

    #[test]
    fn the_folder_of_a_sign_out_and_a_kept_copy_are_both_listed() {
        let mut config = DesktopConfig::default();
        config.note_kept_unsent(Some(&anna()), "sign-out".into());
        assert!(config.note_kept_copy(&anna(), "copy".into()));
        assert_eq!(shown(&config, &anna()), ["sign-out", "copy"]);
        assert!(config.forget_kept_unsent(&anna(), "copy"));
        assert_eq!(shown(&config, &anna()), ["sign-out"]);
        assert!(config.kept_copies_of.is_empty(), "an empty list goes with its tag");
    }

    #[test]
    fn the_five_newest_are_shown_and_a_dismiss_brings_the_next() {
        let mut config = DesktopConfig::default();
        for n in 1..=7 {
            assert!(config.note_kept_copy(&anna(), format!("copy {n}")));
        }
        assert_eq!(shown(&config, &anna()), ["copy 7", "copy 6", "copy 5", "copy 4", "copy 3"]);
        assert!(config.forget_kept_unsent(&anna(), "copy 6"));
        assert_eq!(shown(&config, &anna()), ["copy 7", "copy 5", "copy 4", "copy 3", "copy 2"]);
    }

    #[test]
    fn a_dismiss_of_another_accounts_folder_changes_nothing() {
        let mut config = DesktopConfig::default();
        assert!(config.note_kept_copy(&anna(), "a1".into()));
        assert!(!config.forget_kept_unsent(&ben(), "a1"));
        assert_eq!(shown(&config, &anna()), ["a1"]);
    }

    #[test]
    fn an_owner_without_an_id_notes_nothing() {
        let mut config = DesktopConfig::default();
        assert!(!config.note_kept_copy(&Identity::new(None, Some("anna@example.eu")), "a1".into()));
        assert!(config.kept_copies_of.is_empty());
    }
}
