//! The upgrade of a lower photo preview (dm-160 declares it, dm-162 fills it): the original (a local copy, or downloaded
//! into memory) decoded, a preview made at the account's px, sealed, stored on the server and kept here
//! ([`Engine::remake_preview_for`]). This stub starts nothing and answers [`UpgradeState::Idle`] for every file.
//!
//! Must not: log a name, a path, an id or a byte value.

use beebeeb_engine::photo_previews::PreviewSetting;

/// Where the original comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeFrom {
    /// The copy in the sync folder on this PC.
    LocalCopy,
    /// Downloaded into memory.
    Download,
}

/// Why an upgrade did not finish. Fixed words only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeFailed {
    Offline,
    /// The original did not decode, or Beebeeb refused the preview.
    Refused,
}

/// Where one file's upgrade is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeState {
    Idle,
    Running { done: u64, total: u64 },
    Done,
    Failed(UpgradeFailed),
}

/// The upgrades of lower previews, one per file.
pub trait PreviewUpgrades {
    /// Start upgrading `file_id` to `setting`'s px; `false`: nothing was started.
    fn start(&self, file_id: &str, setting: PreviewSetting, from: UpgradeFrom) -> bool;
    fn state(&self, file_id: &str) -> UpgradeState;
}

/// Starts nothing, answers Idle (dm-162 replaces it).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoUpgrades;

impl PreviewUpgrades for NoUpgrades {
    fn start(&self, _file_id: &str, _setting: PreviewSetting, _from: UpgradeFrom) -> bool {
        false
    }

    fn state(&self, _file_id: &str) -> UpgradeState {
        UpgradeState::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_starts_nothing_and_says_idle() {
        let stub = NoUpgrades;
        assert!(!stub.start("an-id", PreviewSetting::default(), UpgradeFrom::Download));
        assert_eq!(stub.state("an-id"), UpgradeState::Idle);
    }
}
