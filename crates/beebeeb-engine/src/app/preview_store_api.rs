//! The engine's calls over the local preview store (dm-154, [`crate::preview_store`]): the pictures Photos shows,
//! kept sealed on this PC so they are not fetched again.
//!
//! - Every call is FOR a session: the account key is copied only while that session is the one in memory, and a
//!   picture is handed over only while it still is.
//! - The cap is this PC's, in the settings file ([`DesktopConfig::preview_store_cap_bytes`]); absent, it is
//!   [`default_cap_bytes`] of this disk. It is read once for a session, not on every picture;
//!   [`Engine::set_preview_store_cap_for`] is the setting's one writer and replaces the value read.
//! - Sign-out and account switch call [`Engine::wipe_preview_store_at_session_end`]; quit and lock keep the store.
//!
//! BLOCKS: the disk. Must not: log a name, an id, a path or a byte.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use beebeeb_core::kdf::MasterKey;
use zeroize::Zeroizing;

use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::config::DesktopConfig;
use crate::preview_store::{
    cap_range, default_cap_bytes, disk_space, wipe_account, PictureSlot, PreviewStore, StoreRefused, StoreUsage,
    StoredPicture,
};

/// The cap read for a session, by store (state folder, account): the settings file is read and parsed once for a
/// session, not on every picture read and kept.
static CAPS: Mutex<BTreeMap<(PathBuf, String), (SessionGeneration, u64)>> = Mutex::new(BTreeMap::new());

impl<C: CredentialStores> Engine<C> {
    /// The cap in force for `session`: read once ([`Self::read_preview_store_cap`]), then from memory.
    fn preview_store_cap(&self, session: SessionGeneration) -> u64 {
        let store = (self.config.state_dir.clone(), self.config.account_id.clone());
        let mut caps = CAPS.lock().unwrap_or_else(|p| p.into_inner());
        match caps.get(&store) {
            Some((read_for, cap)) if *read_for == session => *cap,
            _ => {
                let cap = self.read_preview_store_cap();
                caps.insert(store, (session, cap));
                cap
            }
        }
    }

    /// The cap as the disk has it: the setting of this PC, else the default of this disk.
    fn read_preview_store_cap(&self) -> u64 {
        if let Some(cap) = DesktopConfig::load_for(self.identity)
            .ok()
            .and_then(|c| c.preview_store_cap_bytes)
        {
            return cap;
        }
        match disk_space(&self.config.state_dir) {
            Some((total, _)) => default_cap_bytes(total),
            None => crate::preview_store::DEFAULT_CAP_CEILING_BYTES,
        }
    }

    /// Run `with` over this account's store, with the key copied under `session`. The key comes back for the
    /// hand-over check. (The key is read through the thumbnail cache's one reader.)
    fn with_preview_store<T>(
        &self,
        session: SessionGeneration,
        with: impl FnOnce(&mut PreviewStore<'_>) -> T,
    ) -> Option<(T, Zeroizing<[u8; 32]>)> {
        let ((), key) = self.with_thumb_cache(session, |_| ())?;
        let master = MasterKey::from_bytes(*key);
        let mut store = PreviewStore::new(
            &self.config.state_dir,
            &self.config.account_id,
            &master,
            self.preview_store_cap(session),
        );
        Some((with(&mut store), key))
    }

    /// The newest picture kept for `file_id` in `slot`, FOR `session` (touches its LRU time). `None`: none kept, it does
    /// not open, or `session` is not the session in memory.
    pub fn stored_picture_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        slot: PictureSlot,
    ) -> Option<StoredPicture> {
        let (found, key) = self.with_preview_store(session, |store| store.get(file_id, slot))?;
        self.session_is_still(session, &key).then_some(found).flatten()
    }

    /// Whether a picture is kept for `file_id` in `slot`, FOR `session`: its entry is there. Nothing is read, decrypted
    /// or touched (the LRU order stays), so it says nothing about the entry's version or whether it opens.
    pub fn picture_is_stored_for(&self, session: SessionGeneration, file_id: &str, slot: PictureSlot) -> bool {
        self.with_preview_store(session, |store| store.has(file_id, slot))
            .is_some_and(|(has, key)| has && self.session_is_still(session, &key))
    }

    /// [`Self::stored_picture_for`], only if it was made from `version`, or from the content `content_version` under another
    /// name or in another place (0: not known). Any other is stale.
    pub fn stored_picture_at_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        slot: PictureSlot,
        version: i64,
        content_version: i64,
    ) -> Option<StoredPicture> {
        let (found, key) =
            self.with_preview_store(session, |store| store.get_at(file_id, slot, version, content_version))?;
        self.session_is_still(session, &key).then_some(found).flatten()
    }

    /// WRITES (the disk): keep `picture` for `file_id`, sealed, FOR `session`; the store is trimmed to its cap.
    pub fn keep_picture_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        picture: StoredPicture,
    ) -> Result<(), StoreRefused> {
        let (result, key) = self
            .with_preview_store(session, |store| store.put(file_id, &picture))
            .ok_or(StoreRefused::NotSignedIn)?;
        result?;
        // Kept under a session that ended meanwhile: the wipe may have run before the write landed. Take it back.
        if !self.session_is_still(session, &key) {
            self.wipe_preview_store_at_session_end();
            return Err(StoreRefused::NotSignedIn);
        }
        Ok(())
    }

    /// What the store takes now, FOR `session`.
    pub fn preview_store_usage_for(&self, session: SessionGeneration) -> Option<StoreUsage> {
        let (usage, key) = self.with_preview_store(session, |store| store.usage())?;
        self.session_is_still(session, &key).then_some(usage)
    }

    /// WRITES (the settings file, the disk): set this PC's cap (1 GB to half the free space) and trim the store to it
    /// at once.
    pub fn set_preview_store_cap_for(
        &self,
        session: SessionGeneration,
        cap_bytes: u64,
    ) -> Result<StoreUsage, StoreRefused> {
        let free = disk_space(&self.config.state_dir).map(|(_, free)| free);
        let (low, high) = cap_range(free);
        if cap_bytes < low || cap_bytes > high {
            return Err(StoreRefused::Refused);
        }
        // Only a signed-in session sets it.
        self.with_thumb_cache(session, |_| ())
            .ok_or(StoreRefused::NotSignedIn)?;
        DesktopConfig::update_for(self.identity, |cfg| {
            cfg.preview_store_cap_bytes = Some(cap_bytes);
            (true, ())
        })
        .map_err(|_| StoreRefused::Failed)?;
        CAPS.lock().unwrap_or_else(|p| p.into_inner()).insert(
            (self.config.state_dir.clone(), self.config.account_id.clone()),
            (session, cap_bytes),
        );
        let (usage, _) = self
            .with_preview_store(session, |store| store.set_cap(cap_bytes))
            .ok_or(StoreRefused::NotSignedIn)?;
        Ok(usage)
    }

    /// WRITES (the disk): delete every picture of the account's store, FOR `session`.
    pub fn clear_preview_store_for(&self, session: SessionGeneration) {
        if self.with_thumb_cache(session, |_| ()).is_some() {
            self.wipe_preview_store_at_session_end();
        }
    }

    /// WRITES (the disk), at sign-out and account switch: every stored picture of this account goes. A failure is
    /// logged (no name, no path) and does not stop the sign-out.
    pub(crate) fn wipe_preview_store_at_session_end(&self) {
        // The account the session belonged to (the runtime's id), not whatever `config.account_id` names after a switch.
        if wipe_account(&self.config.state_dir, self.acct.id.as_str()).is_err() {
            tracing::warn!("preview store not deleted at session end");
        }
    }
}

#[cfg(test)]
#[path = "preview_store_api_tests.rs"]
mod sign_out_tests;
