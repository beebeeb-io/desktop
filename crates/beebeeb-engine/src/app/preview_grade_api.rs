//! The engine's calls for the per-photo preview check (dm-155): which photos' stored previews were made under a
//! lower setting than the account's now ([`Engine::preview_states_for`]), and a photo's stored preview as a picture
//! ([`Engine::stored_preview_for`]).
//!
//! Session rule as [`super::photos_api`]: everything is asked FOR a session; the key and token are copied only while
//! it is the session in memory, and a picture is handed over only while it still is.
//!
//! The stored preview is opened with the preview recipe ([`crate::photo_previews::seal`]: the key derived from the file
//! id), the one 160 and the phone seal it with, not the thumbnail subkey: a preview does not open under that.
//!
//! BLOCKS: the network and the disk. Must not: log a name, an id, a key or a byte value; write a plaintext to disk
//! (the store seals what it keeps).

use std::collections::HashMap;
use std::time::Duration;

use beebeeb_core::item_id::{ItemClass, item_class};
use zeroize::Zeroizing;

use super::photo_previews_api::PreviewsRefused;
use super::photos_api::{ThumbRefused, rate_limit_of};
use super::settings_api::{AccountCallError, kind_of};
use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::engine_bridge::error_http_status;
use crate::photo_previews::{PreviewFormat, PreviewState, seal};
use crate::preview_store::{PictureFormat, PictureSlot, StoreRefused, StoredPicture};
use crate::state_db::FileStatus;

#[cfg(test)]
#[path = "preview_grade_api_tests.rs"]
mod tests;

/// The largest sealed preview that is read (a 3840 px JPEG is a few MB).
const MAX_SEALED: usize = 64 * 1024 * 1024;

fn picture_format(format: PreviewFormat) -> PictureFormat {
    match format {
        PreviewFormat::Heic => PictureFormat::Heic,
        PreviewFormat::Jpeg => PictureFormat::Jpeg,
    }
}

/// The kept picture is the one the server lists: same long edge, format and size.
pub fn kept_matches(kept: &StoredPicture, expected: &PreviewState) -> bool {
    expected.has_preview
        && Some(kept.px) == expected.px
        && Some(kept.format) == expected.format.map(picture_format)
        && kept.server_bytes.is_some()
        && kept.server_bytes == expected.bytes
}

fn fetch_failure(error: &anyhow::Error) -> ThumbRefused {
    if matches!(error_http_status(error), Some(403 | 404)) {
        return ThumbRefused::NoThumbnail;
    }
    // A 429 backs off as the fill does: its Retry-After, a minute when it named none.
    if let Some(retry_after) = rate_limit_of(error) {
        return ThumbRefused::RateLimited { retry_after };
    }
    if error_http_status(error) == Some(429) {
        return ThumbRefused::RateLimited {
            retry_after: Duration::from_secs(60),
        };
    }
    match kind_of(error) {
        AccountCallError::SessionEnded => ThumbRefused::SessionEnded,
        AccountCallError::Offline => ThumbRefused::Offline,
        AccountCallError::NotSignedIn => ThumbRefused::NotSignedIn,
        AccountCallError::Unavailable | AccountCallError::ServerError | AccountCallError::Unreadable => {
            ThumbRefused::Failed
        }
    }
}

impl<C: CredentialStores> Engine<C> {
    /// The preview facts of the account's OWN media files (`GET /files/media`), by id, FOR `session`. A file that is
    /// not in it (another's, a folder, not an owner id) is unknown: never Lower.
    pub fn preview_states_for(
        &self,
        session: SessionGeneration,
    ) -> Result<HashMap<String, PreviewState>, PreviewsRefused> {
        let states = self
            // The media list of a large account is a bulk read: its own ceiling decides, not the page's 20 s.
            .account_call_for_within(session, super::settings_api::LONG_CALL_WITHIN, |api| async move {
                self.shared_media_read(session, &api, false).await
            })
            .map_err(|error| match error {
                AccountCallError::NotSignedIn => PreviewsRefused::NotSignedIn,
                AccountCallError::SessionEnded => PreviewsRefused::SessionEnded,
                AccountCallError::Offline | AccountCallError::Unavailable => PreviewsRefused::Offline,
                AccountCallError::ServerError | AccountCallError::Unreadable => PreviewsRefused::Failed,
            })?;
        if !self.acct.session_unchanged_since(session) {
            return Err(PreviewsRefused::NotSignedIn);
        }
        Ok(states
            .iter()
            .filter(|state| matches!(item_class(&state.id), Ok(ItemClass::Owner)))
            .map(|state| (state.id.clone(), state.clone()))
            .collect())
    }

    /// The preview kept on this PC for the version of `file_id` that is here, FOR `session`: it shows while the account is
    /// asked about it. `None`: none is kept or it is of another version, or this PC is sending a change of the file.
    /// No network.
    pub fn kept_preview_for(&self, session: SessionGeneration, file_id: &str) -> Option<StoredPicture> {
        let state = self.local_state().ok().filter(|state| state.session() == session)?;
        // The viewer keeps it at the row's own time, a remake at the contract's version ([`crate::preview_store`]).
        let (time, version) = state
            .with_shared(|db| {
                let row = db.get_file(file_id).ok().flatten()?;
                let contract = db.get_file_contract_state(file_id).ok().flatten();
                (row.status != FileStatus::Uploading)
                    .then(|| (row.remote_updated_at, contract.map(|contract| contract.current_version)))
            })
            .ok()??;
        self.stored_picture_for(session, file_id, PictureSlot::Preview)
            .filter(|kept| kept.version > 0 && (kept.version == time || Some(kept.version) == version))
    }

    /// The stored preview of `file_id`, which the server lists as `expected`, FOR `session`: the store's entry when its
    /// long edge, format and size match, else the preview fetched, opened in memory, and kept in the store.
    pub fn stored_preview_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        expected: &PreviewState,
    ) -> Result<StoredPicture, ThumbRefused> {
        let (Some(px), Some(format), true) = (expected.px, expected.format, expected.has_preview) else {
            return Err(ThumbRefused::NoThumbnail);
        };
        if let Some(kept) = self.stored_picture_for(session, file_id, PictureSlot::Preview)
            && kept_matches(&kept, expected)
        {
            return Ok(kept);
        }
        // The key of the session asked for, copied only while it is the session in memory.
        let ((), key) = self
            .with_thumb_cache(session, |_| ())
            .ok_or(ThumbRefused::NotSignedIn)?;
        let id = file_id.to_string();
        let sealed = self
            .account_call_for(session, move |api| async move {
                Ok(api
                    .download_thumbnail(&id, "preview")
                    .await
                    .map_err(|error| fetch_failure(&error)))
            })
            .map_err(|error| match error {
                AccountCallError::NotSignedIn => ThumbRefused::NotSignedIn,
                AccountCallError::SessionEnded => ThumbRefused::SessionEnded,
                AccountCallError::Offline => ThumbRefused::Offline,
                AccountCallError::Unavailable | AccountCallError::ServerError | AccountCallError::Unreadable => {
                    ThumbRefused::Failed
                }
            })??;
        if sealed.len() > MAX_SEALED {
            return Err(ThumbRefused::Unreadable);
        }
        let plain = seal::open_preview(&key, file_id, &sealed).map_err(|_| ThumbRefused::Unreadable)?;
        let picture = StoredPicture {
            version: expected.updated_at.unwrap_or(0).max(0),
            content_version: 0,
            slot: PictureSlot::Preview,
            format: picture_format(format),
            px,
            server_bytes: expected.bytes,
            bytes: Zeroizing::new(plain.to_vec()),
        };
        if !self.session_is_still(session, &key) {
            return Err(ThumbRefused::NotSignedIn);
        }
        // Kept for the next look. A refusal (the store holds a newer one, the disk) does not lose this picture.
        if let Err(StoreRefused::NotSignedIn) = self.keep_picture_for(
            session,
            file_id,
            StoredPicture {
                version: picture.version,
                content_version: picture.content_version,
                slot: picture.slot,
                format: picture.format,
                px: picture.px,
                server_bytes: picture.server_bytes,
                bytes: Zeroizing::new(picture.bytes.to_vec()),
            },
        ) {
            return Err(ThumbRefused::NotSignedIn);
        }
        Ok(picture)
    }
}
