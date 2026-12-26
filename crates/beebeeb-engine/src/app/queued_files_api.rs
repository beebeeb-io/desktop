//! The Files window's changes on a Mac (New folder, New file, Rename, Move, Duplicate, dropped and picked files): each
//! is the queued write Finder's own change makes ([`crate::file_ops::queued`]), for the signed-in session. The row is
//! in the local state when this returns (the list shows it), and Finder is told AT ONCE (fix-all 2, item 12): the
//! working set and the folders the change touched, the old parent and the new one ([`tell_finder`]); the runner's next
//! queue step signals the ids again once the change is sent, and a nudge makes that now.
//!
//! BLOCKS: the state database; a Duplicate of a file downloads and decrypts it (up to [`DUPLICATE_MAX`]). A worker's.
//! Must not: log a name, a path or a byte.

use std::path::PathBuf;
use std::sync::Arc;

use super::{CredentialStores, Engine};
use crate::api_client::ApiClient;
use crate::drive_v2::{case_place, DriveError};
use crate::engine_bridge::EngineBridge;
use crate::file_ops::{self, queued};
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
use crate::file_provider_port::{FinderTell, containers_of, tell_finder};

/// The most bytes of one file a Duplicate holds in memory (the viewer's limit).
pub const DUPLICATE_MAX: u64 = 64 * 1024 * 1024;

impl<C: CredentialStores> Engine<C> {
    /// Run `queue` with a bridge on the session's own state and credentials, then tell Finder about `queue`'s ids.
    fn queued_files<T>(
        &self,
        queue: impl FnOnce(&EngineBridge, &mut Vec<String>) -> Result<T, DriveError>,
    ) -> Result<T, DriveError> {
        let state = self.local_state_for_changes().map_err(|_| DriveError::SignedOut)?;
        let (token, key) = self
            .edit_credentials(state.session())
            .map_err(|_| DriveError::SignedOut)?;
        // The ids queued before an error are told to Finder too: their rows are in the list and their ops are due.
        let (answer, ids, containers) = state
            .with_shared(|db| {
                let api = Arc::new(ApiClient::new(self.config.api_base.clone(), token, *key));
                // What the edit logs for the working set is read from here on: the folders a move left are in it.
                #[cfg(any(target_os = "macos", test, feature = "test-support"))]
                let tip = db.fp_change_tip().unwrap_or(0);
                let mut ids = Vec::new();
                let answer = queue(&EngineBridge::new(self.identity, db.clone(), api), &mut ids);
                #[cfg(any(target_os = "macos", test, feature = "test-support"))]
                let containers = containers_of(&db, &ids, tip);
                #[cfg(not(any(target_os = "macos", test, feature = "test-support")))]
                let containers = ();
                (answer, ids, containers)
            })
            .map_err(|_| DriveError::SignedOut)?;
        if !ids.is_empty() {
            // At once, from a thread of its own: the rows and the log are written, so the extension's next read has the
            // change. A working set that could not be told is owed to the next tick (`tell_finder`).
            #[cfg(any(target_os = "macos", test, feature = "test-support"))]
            tell_finder(FinderTell {
                working_set: true,
                ids,
                containers,
            });
            #[cfg(not(any(target_os = "macos", test, feature = "test-support")))]
            let () = containers;
            self.nudge_runner();
        }
        answer
    }

    /// New folder named `name` in the folder `parent` (`None`: the top). Returns its id.
    pub fn queued_new_folder(&self, parent: Option<&str>, name: &str) -> Result<String, DriveError> {
        self.queued_files(|bridge, ids| {
            let parent = file_ops::resolve_folder(bridge.db(), parent)?;
            let id = queued::create_folder(bridge, parent.as_ref(), name)?;
            ids.push(id.clone());
            Ok(id)
        })
    }

    /// A new file named `name` holding `bytes` in the folder `folder` (`None`: the top). Returns its id.
    pub fn queued_new_file(&self, folder: Option<&str>, name: &str, bytes: &[u8]) -> Result<String, DriveError> {
        self.queued_files(|bridge, ids| {
            let parent = file_ops::resolve_folder(bridge.db(), folder)?;
            let id = queued::create_file(bridge, parent.as_ref(), name, bytes)?;
            ids.push(id.clone());
            Ok(id)
        })
    }

    /// Rename the item `id`. On Windows only an item whose name it allows no file for, or one whose entry still has the
    /// new name: any other is renamed on disk.
    pub fn queued_rename(&self, id: &str, name: &str) -> Result<(), DriveError> {
        let sync_root = if cfg!(target_os = "windows") {
            Some(self.sync_root().map_err(|_| DriveError::Failed("sync root"))?)
        } else {
            None
        };
        self.queued_files(|bridge, ids| {
            let entry = file_ops::resolve(bridge.db(), id)?;
            if let Some(sync_root) = &sync_root {
                // Renamed elsewhere since the caller looked: its entry may be on disk now.
                if case_place::has_place_on_windows(&entry.path)
                    && !file_ops::has_the_name_on_disk(bridge.db(), &entry, name)?
                {
                    return Err(DriveError::Conflict);
                }
                queued::refuse_anothers_place(bridge.db(), sync_root, &entry, name)?;
            }
            ids.push(queued::rename(bridge, &entry, name)?);
            if let Some(sync_root) = &sync_root
                && let Err(error) = queued::online_only_where_nothing_is(bridge.db(), sync_root, id)
            {
                tracing::warn!(?error, "queued rename: could not set the files that are not on disk to online only");
            }
            Ok(())
        })
    }

    /// Move the items `ids` into the folder `folder` (`None`: the top).
    pub fn queued_move(&self, ids: &[String], folder: Option<&str>) -> Result<(), DriveError> {
        self.queued_files(|bridge, queued_ids| {
            let entries = ids
                .iter()
                .map(|id| file_ops::resolve(bridge.db(), id))
                .collect::<Result<Vec<_>, _>>()?;
            let target = file_ops::resolve_folder(bridge.db(), folder)?;
            queued::move_items(bridge, &entries, target.as_ref(), queued_ids)
        })
    }

    /// A copy of each of the items `ids`, next to it.
    pub fn queued_duplicate(&self, ids: &[String]) -> Result<(), DriveError> {
        self.queued_duplicate_using(ids, &|entry| self.download_for_duplicate(&entry.file_id))
    }

    /// [`Self::queued_duplicate`] with the bytes of each file asked of `bytes_of` (a test's way past the download).
    pub fn queued_duplicate_using(&self, ids: &[String], bytes_of: &queued::BytesOf<'_>) -> Result<(), DriveError> {
        for id in ids {
            self.queued_duplicate_item_using(id, bytes_of)?;
        }
        Ok(())
    }

    /// A copy of the one item `id`, next to it; the copy's id. BLOCKS (the downloads): a worker's.
    pub fn queued_duplicate_item(&self, id: &str) -> Result<String, DriveError> {
        self.queued_duplicate_item_using(id, &|entry| self.download_for_duplicate(&entry.file_id))
    }

    fn queued_duplicate_item_using(&self, id: &str, bytes_of: &queued::BytesOf<'_>) -> Result<String, DriveError> {
        self.queued_files(|bridge, all| {
            let entry = file_ops::resolve(bridge.db(), id)?;
            queued::duplicate(bridge, &entry, bytes_of, all)?;
            all.first().cloned().ok_or(DriveError::Failed("queue"))
        })
    }

    fn download_for_duplicate(&self, file_id: &str) -> Result<Vec<u8>, DriveError> {
        {
            let opened = self
                .open_file_in_memory(
                    file_id,
                    DUPLICATE_MAX,
                    &|_, _| {},
                    &std::sync::atomic::AtomicBool::new(false),
                )
                .map_err(|why| {
                    use super::viewer_api::OpenFileError as E;
                    match why {
                        E::TooLarge { .. } | E::OverLimit => DriveError::TooLarge,
                        E::NotFound => DriveError::NotFound,
                        E::NotSignedIn | E::SessionEnded | E::NotYours => DriveError::SignedOut,
                        _ => DriveError::Failed("download"),
                    }
                })?;
            Ok(opened.bytes.to_vec())
        }
    }

    /// Files and folders of this PC into the folder `folder` (`None`: the top). How many top-level items went in.
    pub fn queued_copy_in(&self, folder: Option<&str>, sources: &[PathBuf]) -> Result<usize, DriveError> {
        self.queued_copy_in_with(folder, sources, &mut queued::Names::default())
    }

    /// [`Self::queued_copy_in`] of a part of a drop. `names` goes along from part to part: the names in the folder are
    /// read once for all of them, not once for each file.
    pub fn queued_copy_in_with(
        &self,
        folder: Option<&str>,
        sources: &[PathBuf],
        names: &mut queued::Names,
    ) -> Result<usize, DriveError> {
        self.queued_files(|bridge, ids| {
            let parent = file_ops::resolve_folder(bridge.db(), folder)?;
            queued::copy_in(bridge, parent.as_ref(), sources, ids, names)
        })
    }
}
