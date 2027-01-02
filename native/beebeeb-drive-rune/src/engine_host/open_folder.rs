//! The Beebeeb folder on this PC as a path: the one place the menu's and the tray's "Open in File Explorer" ask.

use std::path::PathBuf;

use beebeeb_engine::app::{CredentialStores, Engine};
use beebeeb_engine::sync_view::Start;

/// Why there is no folder to open: sync is not running for this handle, or no sync root is set yet. The Files
/// source's own refusals for the same read (`local`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NoFolder;

/// The sync root, read as the Files source's `local` reads it: refused while sync is not running, as the published view says
/// (not `Engine::is_syncing`, which waits for a start or a stop that is under way: this runs on the window's thread).
pub(super) fn beebeeb_folder<C: CredentialStores>(engine: &Engine<C>) -> Result<PathBuf, NoFolder> {
    if engine.view().start != Start::Running {
        return Err(NoFolder);
    }
    engine.sync_root().map_err(|_| NoFolder)
}
