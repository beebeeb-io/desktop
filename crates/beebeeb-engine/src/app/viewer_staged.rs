//! A save that is staged on this computer and waiting for its upload, read for an open of the file
//! ([`Engine::open_local_copy_in_memory`]). Child of `viewer_api.rs`.
//!
//! A save of an existing file (the viewer's, the Office editor's, Finder's) is staged as a plain copy in the engine's own
//! staging place and queued as an upload op that carries a write (`files.held_write_id`); the file's row then says
//! `Uploading` and holds the staged copy's size. Neither copy an open otherwise reads holds those bytes: Finder's copy
//! is the version before the save (the File Provider fetches the staged bytes only when something reads the item), and
//! on a Mac the account's own folder holds no copy at all. An open of such a file therefore ended as
//! [`OpenFileError::CopyNotReadable`] ("Couldn't read the copy on this Mac") until the upload had gone through, so a
//! person who saved while Beebeeb could not be reached could not get back into the document they had just saved.
//!
//! The staged copy is read here instead, whatever the copy in Finder or in the account's folder is, when the file's
//! write is queued with a staged copy and the save derives from the version the local state holds now (another
//! device's newer version that was pulled meanwhile makes the save a conflict for Sync history, never the file's text:
//! the "behind" rule), and the copy is not a sealed blob. Such a save that cannot be read (the copy is gone, is not a
//! plain file wholly on disk, is not the length the op recorded when it staged it, or another program holds it) is
//! [`OpenFileError::CopyNotReadable`] and nothing else: the copies in Finder and in the account's folder are the version
//! before the save, and the older version in Beebeeb is never shown in its place. Any other file is left to the copies
//! the open always read.
//!
//! An open for a viewer opening ([`Engine::open_local_copy_for_opening`]) also carries the save on: the text it shows
//! is that save's, so a save of the opening may go after it (`ChainAfter::Only`), and the version the staged save lands
//! as is the opening's own. Without that, the opening's save is refused behind "an earlier change to this file on this
//! computer has not been sent yet" and the person cannot save what they typed.
//!
//! BLOCKS: the local state and the read of one file (a worker's). Must not: log or return a name, a path or a byte.

use super::*;
use crate::state_db::StagedSaveSource;

/// What an open of the local copy does with a staged save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StagedUse {
    /// Nothing: the caller reads a file by its place in the engine's own folder (the media stream), or proves a
    /// download against the copy there.
    Never,
    /// Read it; nothing carries the save on.
    Read,
    /// Read it, and the viewer's opening with this epoch ([`Engine::viewer_opening`]) carries the save on.
    Continue(u64),
}

/// How many times a read starts over because the file's write was replaced by a newer save while it ran.
const REPLACED_TRIES: u32 = 3;

/// A staged save that cannot be read: the refusal, with one line saying which check failed (fixed words, never a name,
/// an id or a path).
fn unreadable(why: &str) -> OpenFileError {
    eprintln!("open: the staged copy of a save not sent yet could not be read: {why}");
    tracing::info!("viewer: the staged copy of a save not sent yet could not be read");
    OpenFileError::CopyNotReadable
}

impl<C: CredentialStores> Engine<C> {
    /// The staged copy of the save of `file_id` that is waiting for its upload, as an opened copy. `Ok(None)`: no such
    /// save is staged (or it is not made from the version the local state holds, or is sealed): the caller goes on to the
    /// copies it always read. A staged save that cannot be read, and one that was replaced or landed while the read ran,
    /// is [`OpenFileError::CopyNotReadable`] (asked again on Try again), never an older save's bytes.
    /// `window`: the id the asking window has for the file; its opening is known by that one.
    pub(super) fn open_staged_copy(
        &self,
        file_id: &str,
        window: &str,
        max_bytes: u64,
        cancel: &AtomicBool,
        turn: SessionGeneration,
        how: StagedUse,
    ) -> Result<Option<OpenedLocalCopy>, OpenFileError> {
        if how == StagedUse::Never {
            return Ok(None);
        }
        // The key of the session the read is for, copied as every hand-over copies it: the hand-over below asks
        // whether it is still that session.
        let key = self.key_for_the_hand_over(turn)?;
        let still = || self.acct.session_unchanged_since(turn);
        let mut replaced = false;
        for _ in 0..=REPLACED_TRIES {
            let Some(save) = self.staged_save_of(file_id)? else {
                return if replaced {
                    Err(unreadable("the save landed while it was read"))
                } else {
                    Ok(None)
                };
            };
            let sealed = save
                .metadata
                .as_ref()
                .is_some_and(crate::engine_bridge::is_sealed_office);
            if sealed || save.base != save.current_version {
                return Ok(None);
            }
            let path = Path::new(&save.payload_path);
            // The length the op recorded when it staged the copy, when it did.
            let recorded = save
                .metadata
                .as_ref()
                .and_then(|metadata| metadata["size_bytes"].as_i64());
            let recorded_length = |length: &u64| recorded.is_none_or(|size| u64::try_from(size).ok() == Some(*length));
            // A plain file wholly on disk, of the length the op recorded when it staged the copy.
            let Some(length) = wholly_here(path).filter(recorded_length) else {
                return Err(unreadable(
                    "not a plain file wholly on disk, or not the length it was staged with",
                ));
            };
            if length > max_bytes {
                return Err(OpenFileError::TooLarge { size: length });
            }
            let began = std::time::Instant::now();
            let bytes = match read_bounded(path, length, max_bytes, cancel, &still) {
                Ok(bytes) => bytes,
                Err(ReadStopped::Refused(error)) => return Err(error),
                // Not readable. Its own write still queued: it cannot be read as things are. Otherwise the write landed
                // or was replaced, and its copy went with it: asked again.
                Err(ReadStopped::Unreadable | ReadStopped::Grew) => {
                    if self.is_still_the_write(file_id, &save)? {
                        return Err(unreadable("another program holds it, or it cannot be opened"));
                    }
                    replaced = true;
                    continue;
                }
            };
            // A newer save moves the staged copy on while this one was read: those bytes are not the newest.
            if !self.is_still_the_write(file_id, &save)? {
                replaced = true;
                continue;
            }
            if !self.session_is_still(turn, &key) {
                return Err(OpenFileError::NotSignedIn);
            }
            let continued = match how {
                StagedUse::Continue(opening) if !save.parked => {
                    self.continue_unsent_save(turn, window, opening, &save)
                }
                _ => false,
            };
            let only_here = self
                .local_state()
                .is_ok_and(|state| state.with(|db| db.is_new_in_share(file_id).unwrap_or(false)).unwrap_or(false));
            let staged = StagedSave {
                base: save.base,
                saved_at: save.queued_at,
                // A save held back (parked) is not on its way.
                uploading: !save.parked && !only_here && self.unsent_save_is_uploading(),
                only_here,
                continued,
                own: save.metadata.as_ref().is_some_and(|metadata| metadata["made_in_app"] == true),
            };
            let read_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
            let kb = bytes.len() as u64 / 1024;
            // Numbers and words only: never a name, an id or a path.
            eprintln!(
                "open: local copy is the staged copy of a save not sent yet \
                 (made from version {}, {kb} KB, read in {read_ms} ms, carried on: {continued})",
                save.base
            );
            tracing::info!(
                base = save.base,
                kb,
                read_ms,
                continued,
                "viewer: local copy is the staged copy of a save not sent yet"
            );
            return Ok(Some(OpenedLocalCopy {
                session: turn,
                bytes,
                copy: OnThisPc::NotSentYet,
                staged: Some(staged),
            }));
        }
        Err(unreadable("the save was replaced or landed while it was read"))
    }

    /// The save of `file_id` that is staged here and waiting for its upload, from the local state.
    fn staged_save_of(&self, file_id: &str) -> Result<Option<StagedSaveSource>, OpenFileError> {
        self.local_state()
            .map_err(refused)?
            .with(|db| db.staged_save_source(file_id))
            .map_err(refused)?
            .map_err(|_| OpenFileError::Failed)
    }

    /// `save` is still the write `file_id` holds, with its op queued.
    fn is_still_the_write(&self, file_id: &str, save: &StagedSaveSource) -> Result<bool, OpenFileError> {
        Ok(self
            .staged_save_of(file_id)?
            .is_some_and(|now| now.write_id == save.write_id && now.op_id == save.op_id))
    }
}
