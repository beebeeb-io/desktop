//! LD-0113: backups from source (spec 2026-11-06). The person's own folders are read in place and uploaded into
//! `Backups/<device>/<category>` on the server; nothing is copied into the sync root.
//!
//! - `host`: `DesktopBackupHost`, desktop's `BackupHost` for core's pass.
//! - `scheduler`: when the passes run (the 10-minute pass and the debounced one after a change); it replaces the
//!   old mirror.
//! - `change_check`: a file changed with its size and date kept (Windows); `content_seen`: what it compares with.
//! - `device`: this device for core's identity rule (its name from today's source, its machine-derived id).
//! - `failures`: why a file could not be backed up, in words.
//! - `sources`: what a backup may read from (never the sync root) and what its walk leaves out.
//! - `kfm`: a known folder OneDrive's Known Folder Move has moved, asked about once (Amendment 9).
//! - `layout`: where the backup lives on the server: the Backups root (found, claimed or created, legacy duplicates
//!   merged) and this device's folder (core's identity rule, the device manifest written on adoption and creation).

#[cfg(target_os = "windows")]
pub mod change_check;
pub mod content_seen;
pub mod device;
pub mod digest_cache;
pub mod failures;
pub mod host;
pub mod kfm;
pub mod layout;
pub mod scheduler;
pub mod skips;
pub mod sources;
pub mod stats;
pub mod stop;
pub mod tree_cache;

use crate::backup_protect::{OwnBackupFolder, OwnBackups};
use crate::state_db::StateDb;

/// How many moved folders waited for the person's answer at the last read of the settings: the runner's, and the one
/// after a switch or an answer (a paused runner reads nothing).
static UNANSWERED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The switched-on folders that are not backed up until the person says which one to read (a folder can be moved months
/// after it was switched on, so the window says it outside the Backups page too). Never waits. Says something only while sync runs.
pub fn unanswered_folders() -> u32 {
    UNANSWERED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Sync stopped: the next runner's first read says it again.
fn nothing_unanswered() {
    UNANSWERED.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// What this device backs up now, for the drive protection: the device folder's name as the resolved layout has it
/// (core's `find_device_folder`, e.g. `TestPC (a3f2)` after a name collision), never re-derived from the
/// hostname, and the folders that are on with where each is read from. No network. `None` when the settings
/// cannot be read: the caller keeps its last answer (a read error never lifts a protection). Before the layout is
/// resolved the device folder is `None`.
pub fn own_backups(identity: &'static crate::identity::EngineIdentity, db: &StateDb) -> Option<OwnBackups> {
    let cfg = crate::config::DesktopConfig::load_for(identity).ok()?;
    let on = sources_for_database(db, &cfg, None, None, kfm::known_folder_paths);
    Some(own_backups_for(db, &on))
}

/// What the settings back up for the account the local data in `db` is bound to (S13): its switched-on known folders,
/// read from where its answers say, then its own chosen folders (DW-0737, P3-8; an untagged one is nobody's). A state
/// with no owner backs up nothing. The runner's passes (`questions`: where a moved folder's question is asked and
/// settled; `sync_root`: a chosen folder that lies over it is not passed) and the drive protection's quiet read.
pub(crate) fn sources_for_database(
    db: &StateDb,
    cfg: &crate::config::DesktopConfig,
    questions: Option<&StateDb>,
    sync_root: Option<&std::path::Path>,
    paths: impl Fn(&str) -> kfm::KnownFolderPaths,
) -> Vec<scheduler::BackupSource> {
    let owner = db.owner().ok().flatten();
    let keys = cfg.backup_keys_for(owner.as_ref());
    let answers = cfg.backup_sources_chosen_for(owner.as_ref());
    let read = sources::backup_sources_with(questions, &keys, &answers, paths);
    UNANSWERED.store(read.waiting, std::sync::atomic::Ordering::Relaxed);
    let mut on = read.sources;
    on.extend(sources::chosen_sources(
        &crate::app::bindings::backup_folders::runner_chosen(db, cfg),
        &keys,
        sync_root,
    ));
    on
}

pub fn own_backups_for(db: &StateDb, sources: &[scheduler::BackupSource]) -> OwnBackups {
    OwnBackups {
        device_folder: db
            .backup_layout()
            .ok()
            .flatten()
            .map(|layout| layout.device_folder_name),
        folders: sources
            .iter()
            .map(|source| OwnBackupFolder {
                display_name: source.category.display_name().to_string(),
                source_path: source.path.clone(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The device folder protection guards is the one the layout resolved (`TestPC (a3f2)` after a collision),
    /// never `sanitize_device_segment` of the hostname; before the layout exists there is none.
    #[test]
    fn own_backups_names_the_resolved_device_folder() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.set_owner(&crate::account_binding::Identity::new(Some("u-a"), None))
            .unwrap();
        let sources = [scheduler::BackupSource {
            category: beebeeb_types::backup::Category::Pictures,
            path: dir.path().join("Pictures"),
        }];
        assert_eq!(
            own_backups_for(&db, &sources).device_folder,
            None,
            "no layout, no device folder"
        );

        let layout = crate::state_db::BackupLayout {
            root_id: "0193b1a6-0000-7000-8000-000000000001".into(),
            device_folder_id: "0193b1a6-0000-7000-8000-000000000002".into(),
            device_folder_name: "TestPC (a3f2)".into(),
        };
        assert!(db.set_backup_layout(&layout).unwrap());
        let own = own_backups_for(&db, &sources);
        assert_eq!(own.device_folder.as_deref(), Some("TestPC (a3f2)"));
        assert_eq!(
            own.folders,
            vec![OwnBackupFolder {
                display_name: "Pictures".into(),
                source_path: dir.path().join("Pictures")
            }]
        );
    }
}
