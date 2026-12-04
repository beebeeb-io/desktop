//! The engine's calls over the local preview store (dm-154, [`crate::preview_store`]): the pictures Photos shows,
//! kept sealed on this PC so they are not fetched again.
//!
//! - Every call is FOR a session: the account key is copied only while that session is the one in memory, and a
//!   picture is handed over only while it still is.
//! - The cap is this PC's, in the settings file ([`DesktopConfig::preview_store_cap_bytes`]); absent, it is
//!   [`default_cap_bytes`] of this disk.
//! - Sign-out and account switch call [`Engine::wipe_preview_store_at_session_end`]; quit and lock keep the store.
//!
//! BLOCKS: the disk. Must not: log a name, an id, a path or a byte.

use beebeeb_core::kdf::MasterKey;
use zeroize::Zeroizing;

use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::config::DesktopConfig;
use crate::preview_store::{
    cap_range, default_cap_bytes, disk_space, wipe_account, PictureSlot, PreviewStore, StoreRefused, StoreUsage,
    StoredPicture,
};

impl<C: CredentialStores> Engine<C> {
    /// The cap in force: the setting of this PC, else the default of this disk.
    fn preview_store_cap(&self) -> u64 {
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
            self.preview_store_cap(),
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

    /// [`Self::stored_picture_for`], only if it was made from `version` (another version's is stale).
    pub fn stored_picture_at_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        slot: PictureSlot,
        version: i64,
    ) -> Option<StoredPicture> {
        let (found, key) = self.with_preview_store(session, |store| store.get_at(file_id, slot, version))?;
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
        if wipe_account(&self.config.state_dir, &self.config.account_id).is_err() {
            tracing::warn!("preview store not deleted at session end");
        }
    }
}

#[cfg(test)]
mod sign_out_tests {
    use super::*;
    use crate::account::SessionTransition;
    use crate::host::ChannelHost;
    use crate::identity::TEST;
    use crate::preview_store::PictureFormat;
    use crate::session::Session;
    use crate::signin::memory_store::MemoryCredentials;

    const FILE: &str = "0190d8a6-1b2c-7d3e-8f40-0123456789ab";

    fn engine_with_a_session(account: &str) -> Engine<MemoryCredentials> {
        let (host, _messages) = ChannelHost::new(|| {});
        let config = super::super::EngineConfig {
            account_id: account.into(),
            state_dir: crate::state_paths::init_for_test(),
            api_base: "http://127.0.0.1:9".into(),
        };
        let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens");
        {
            let _writes = engine.writes.write().unwrap();
            engine
                .acct
                .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
            *engine.acct.session.lock().unwrap() = Some(Session {
                token: "an-invented-token".into(),
                master_key: [7; 32],
                email: None,
            });
        }
        engine
    }

    fn picture() -> StoredPicture {
        StoredPicture {
            version: 1,
            slot: PictureSlot::Medium,
            format: PictureFormat::Jpeg,
            px: 256,
            server_bytes: None,
            bytes: Zeroizing::new(vec![9u8; 2000]),
        }
    }

    fn folder_files(engine: &Engine<MemoryCredentials>) -> usize {
        std::fs::read_dir(crate::preview_store::account_dir(
            &engine.config.state_dir,
            &engine.config.account_id,
        ))
        .map(|rd| rd.flatten().count())
        .unwrap_or(0)
    }

    #[test]
    fn a_sign_out_wipes_the_preview_store() {
        let engine = engine_with_a_session("an-invented-slot-preview-out");
        let session = engine.acct.session_generation();
        engine.keep_picture_for(session, FILE, picture()).expect("kept");
        assert!(folder_files(&engine) > 0);
        assert!(engine.stored_picture_for(session, FILE, PictureSlot::Medium).is_some());
        engine.sign_out_keeping_local_data().expect("signed out");
        assert_eq!(folder_files(&engine), 0, "no picture file is left");
    }
}
