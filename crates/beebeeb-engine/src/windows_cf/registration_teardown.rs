//! Task drive-complete-006b: what the uninstaller asks the app to do before its files go (`beebeeb-drive.exe
//! --uninstall-sync-folder keep|remove`, run by `packaging/windows/hooks.nsh` once the app has stopped).
//!
//! For every sync folder of THIS identity (the Explorer registrations whose id starts `<provider>!`, plus the
//! config's `sync_root`), in this order:
//!   1. [`SyncFolderChoice::KeepDownloaded`] (the default): every placeholder wholly on this PC becomes a plain file
//!      or folder in place (`CfRevertPlaceholder`, children first); a file whose bytes are not all here (cloud-only
//!      or partly fetched) is removed, since it cannot be opened once the folder is unregistered and its content is
//!      on the server. A file that is no placeholder (made here, never sent) and a link are never touched.
//!   2. The Explorer registration goes: the status flyout and thumbnail bindings and their COM classes, the
//!      navigation-pane entry (`StorageProviderSyncRootManager::Unregister`) and our per-user SyncRootManager key
//!      ([`super::unregister_shell_sync_root`]).
//!   3. The Cloud Files registration goes ([`super::unregister_sync_root`]: refused for another provider's folder).
//!   4. [`SyncFolderChoice::Remove`]: the folder is deleted, unless a known folder (Desktop, Documents, …) lives in
//!      it; then it is kept as in step 1 and the report says so.
//!
//! Before that, when the person unticks "Keep downloaded files", the uninstaller asks [`uploads`] whether every file in
//! the folder is on the server (`beebeeb-drive.exe --uninstall-check`), so it can say what deleting the folder loses.
//!
//! Never fetches: no file is opened for its data. A failure on one item is counted and the rest goes on; the
//! process exit code says whether anything was left (the uninstaller carries on either way).

use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

use crate::identity::EngineIdentity;

/// What happens to the sync folder's content on uninstall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncFolderChoice {
    /// Downloaded files stay as plain files; cloud-only ones go.
    KeepDownloaded,
    /// The whole folder goes.
    Remove,
}

impl SyncFolderChoice {
    /// The uninstaller's word: `keep` or `remove`.
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "keep" => Some(Self::KeepDownloaded),
            "remove" => Some(Self::Remove),
            _ => None,
        }
    }
}

/// What one uninstall did, for the log (counts only: names are never logged).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TeardownReport {
    pub roots: usize,
    /// Placeholders (files and folders) made plain.
    pub kept: usize,
    /// Cloud-only or partly fetched files removed.
    pub cloud_only_removed: usize,
    /// Folders deleted whole ([`SyncFolderChoice::Remove`]).
    pub folders_removed: usize,
    /// Remove refused because a known folder is inside; kept instead.
    pub remove_refused: usize,
    /// Items or steps that failed.
    pub failures: usize,
}

/// What the keep walk does with one entry, from what a reparse-point open reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryAction {
    /// A link: leave it, never follow it.
    Leave,
    /// Make it plain if it is a placeholder (a plain file answers "not a cloud file" and is left as it is). A
    /// placeholder wholly on disk does not show the reparse bit to an ordinary process (Windows disguises it), so
    /// the attempt is the test.
    Revert,
    /// A file whose bytes are not all on this PC (`RECALL_ON_DATA_ACCESS`, set only by the Cloud Files filter):
    /// remove it, its content is on the server.
    RemoveCloudOnly,
}

/// Pure: the action for an entry with these attributes. `is_link` is a symlink or a junction (never followed).
pub(crate) fn entry_action(is_dir: bool, is_link: bool, attributes: u32) -> EntryAction {
    if is_link {
        return EntryAction::Leave;
    }
    if !is_dir && attributes & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 != 0 {
        return EntryAction::RemoveCloudOnly;
    }
    EntryAction::Revert
}

/// Pure: whether `path` is `dir` or under it, ignoring case (NTFS).
fn inside(path: &Path, dir: &Path) -> bool {
    let (path, dir) = (
        path.to_string_lossy().to_lowercase(),
        dir.to_string_lossy().to_lowercase(),
    );
    let (path, dir) = (path.trim_end_matches(['/', '\\']), dir.trim_end_matches(['/', '\\']));
    path == dir || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with(['/', '\\']))
}

/// Pure: whether deleting `root` would take a known folder with it (`known` as the shell resolves them now).
pub(crate) fn remove_would_take_known_folder(root: &Path, known: &[PathBuf]) -> bool {
    known.iter().any(|folder| inside(folder, root))
}

/// Pure: the roots to tear down, from the Explorer registrations `(id, path)` and the config's root: those whose
/// id is this provider's (`<provider>!…`, so `Beebeeb!` never matches `BeebeebTest!`), then the config's, each once.
pub(crate) fn roots_to_tear_down(
    provider_name: &str,
    shell_roots: &[(String, PathBuf)],
    config_root: Option<&Path>,
) -> Vec<PathBuf> {
    let prefix = format!("{provider_name}!");
    let mut roots: Vec<PathBuf> = Vec::new();
    let candidates = shell_roots
        .iter()
        .filter(|(id, _)| id.starts_with(&prefix))
        .map(|(_, path)| path.as_path())
        .chain(config_root);
    for path in candidates {
        if !roots.iter().any(|known| inside(known, path) && inside(path, known)) {
            roots.push(path.to_path_buf());
        }
    }
    roots
}

/// Step 1 for one root: make every placeholder wholly on disk plain, remove every file placeholder that is not.
/// One that is not wholly on disk but was changed here is left as it is and counted as a failure.
/// Children first, the root itself last. Counts into `report`.
pub(crate) fn keep_downloaded(root: &Path, report: &mut TeardownReport) {
    walk(root, report);
}

fn walk(path: &Path, report: &mut TeardownReport) {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        report.failures += 1;
        return;
    };
    // std reads a junction as a link too (a name-surrogate reparse point); a cloud placeholder is not one.
    let is_link = metadata.file_type().is_symlink();
    if metadata.is_dir() && !is_link {
        match std::fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => walk(&entry.path(), report),
                        Err(_) => report.failures += 1,
                    }
                }
            }
            Err(_) => report.failures += 1,
        }
    }
    match entry_action(metadata.is_dir(), is_link, metadata.file_attributes()) {
        EntryAction::Leave => {}
        EntryAction::Revert => match revert(path) {
            Ok(true) => report.kept += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(error = %error, "uninstall: a placeholder could not be made plain");
                report.failures += 1;
            }
        },
        EntryAction::RemoveCloudOnly => {
            use crate::engine_bridge::LocalEntry;
            // Changed here before all of it was downloaded, or not readable: what is here may be nowhere else. It stays.
            if !matches!(
                super::placeholders::placeholder_local_entry(path),
                LocalEntry::InSync | LocalEntry::NothingLocal
            ) {
                report.failures += 1;
                return;
            }
            let _writable = super::read_only::Lifted::new(path);
            match std::fs::remove_file(path) {
                Ok(()) => report.cloud_only_removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(error = %error, "uninstall: a cloud-only file could not be removed");
                    report.failures += 1;
                }
            }
        }
    }
}

/// `CfRevertPlaceholder` on `path`. `Ok(false)` when it is not a cloud file after all.
pub(crate) fn revert(path: &Path) -> std::io::Result<bool> {
    const NOT_A_CLOUD_FILE: windows::core::HRESULT = windows::core::HRESULT(0x8007_0178_u32 as i32);
    let _writable = super::read_only::Lifted::new(path);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` outlives both calls; the handle is closed on every path.
    unsafe {
        let handle = CfOpenFileWithOplock(
            windows::core::PCWSTR(wide.as_ptr()),
            CF_OPEN_FILE_FLAG_EXCLUSIVE | CF_OPEN_FILE_FLAG_WRITE_ACCESS,
        )
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?;
        let reverted = CfRevertPlaceholder(handle, CF_REVERT_FLAG_NONE, None);
        CfCloseHandle(handle);
        match reverted {
            Ok(()) => Ok(true),
            Err(error) if error.code() == NOT_A_CLOUD_FILE => Ok(false),
            Err(error) => Err(std::io::Error::from_raw_os_error(error.code().0 & 0xFFFF)),
        }
    }
}

/// Steps 1 to 4 for one root, with the registration teardown passed in (a test passes the QA provider's).
pub(crate) fn tear_down_root(
    root: &Path,
    choice: SyncFolderChoice,
    known_folders: &[PathBuf],
    check_owner: impl FnOnce(&Path) -> anyhow::Result<()>,
    unregister_shell: impl FnOnce(&Path) -> anyhow::Result<()>,
    unregister_cloud_files: impl FnOnce(&Path) -> anyhow::Result<()>,
    report: &mut TeardownReport,
) {
    report.roots += 1;
    // Before anything is walked or deleted: a folder registered to another provider is never ours to touch.
    if let Err(error) = check_owner(root) {
        tracing::warn!(error = %error, "uninstall: the sync folder is not ours; left untouched");
        report.failures += 1;
        return;
    }
    let remove = match choice {
        SyncFolderChoice::Remove if remove_would_take_known_folder(root, known_folders) => {
            tracing::warn!("uninstall: a known folder is inside the sync folder; it is kept, not removed");
            report.remove_refused += 1;
            false
        }
        SyncFolderChoice::Remove => true,
        SyncFolderChoice::KeepDownloaded => false,
    };
    let exists = root.is_dir();
    if exists && !remove {
        keep_downloaded(root, report);
    }
    if let Err(error) = unregister_shell(root) {
        tracing::warn!(error = %error, "uninstall: Explorer registration not removed");
        report.failures += 1;
    }
    let unregistered = unregister_cloud_files(root);
    if let Err(error) = &unregistered {
        tracing::warn!(error = %error, "uninstall: Cloud Files registration not removed");
        report.failures += 1;
    }
    if exists && remove && unregistered.is_ok() {
        match std::fs::remove_dir_all(root) {
            Ok(()) => report.folders_removed += 1,
            Err(error) => {
                tracing::warn!(error = %error, "uninstall: the sync folder could not be removed");
                report.failures += 1;
            }
        }
    }
}

/// The Explorer sync roots registered for this user: `(id, path)`. Empty when they cannot be read.
fn shell_roots() -> Vec<(String, PathBuf)> {
    use windows::Storage::Provider::StorageProviderSyncRootManager;
    let mut found = Vec::new();
    let Ok(roots) = StorageProviderSyncRootManager::GetCurrentSyncRoots() else {
        return found;
    };
    for index in 0..roots.Size().unwrap_or(0) {
        let Ok(info) = roots.GetAt(index) else { continue };
        let (Ok(id), Ok(folder)) = (info.Id(), info.Path()) else {
            continue;
        };
        if let Ok(path) = folder.Path() {
            found.push((id.to_string(), PathBuf::from(path.to_string())));
        }
    }
    found
}

/// Whether every file in the sync folder is on the server, before the folder is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uploads {
    AllUploaded,
    /// At least one file is, or may be, only on this PC.
    MayNotBeUploaded,
    /// A folder or the local state could not be read, or the time ran out.
    NotKnown,
}

/// How long [`uploads`] looks: the uninstaller's page waits for it. A file costs one open for its attributes.
const UPLOADS_LIMIT: Duration = Duration::from_secs(15);

/// Whether deleting the sync folders of `identity` would lose a file. `state_dir` holds its `state.db`. Read-only: it
/// changes nothing and fetches nothing, and the app may be running.
pub fn uploads(identity: &'static EngineIdentity, state_dir: &Path) -> Uploads {
    let known = known_folders();
    let deleted: Vec<PathBuf> = our_roots(identity)
        .into_iter()
        // What `uninstall` leaves alone is not lost: another provider's folder, one a known folder lives in.
        .filter(|root| crate::sync_root_owner::check(identity, root).is_ok())
        .filter(|root| !remove_would_take_known_folder(root, &known))
        .collect();
    if deleted.is_empty() {
        return Uploads::AllUploaded;
    }
    let mut answer = uploads_in_state(&state_dir.join(crate::state_paths::STATE_DB_FILENAME));
    let deadline = Instant::now() + UPLOADS_LIMIT;
    for root in deleted {
        if answer == Uploads::MayNotBeUploaded {
            break;
        }
        match uploads_in_folder(&root, deadline) {
            Uploads::AllUploaded => {}
            other => answer = other,
        }
    }
    answer
}

/// Whether deleting the app data in `state_dir`, with the copies of files saved in the app beside it, would lose a new or
/// changed file that is still to send. The sync folder does not matter here: it may stay. Read-only, as [`uploads`].
pub fn uploads_in_app_data(state_dir: &Path) -> Uploads {
    answer_from_state(&state_dir.join(crate::state_paths::STATE_DB_FILENAME), |db| db.new_or_changed_file_waits())
}

/// What the local state says: a new or changed file in the folder still to send, or a file whose "not in sync" mark
/// is still to be made, so the mark on disk cannot be trusted ([`uploads_in_folder`]). No database: nothing waits.
fn uploads_in_state(path: &Path) -> Uploads {
    answer_from_state(path, |db| {
        if !db.mark_pending_ids()?.is_empty() || !db.list_pending_unknown_orphans(1)?.is_empty() {
            return Ok(true);
        }
        db.new_or_changed_file_waits()
    })
}

/// `waits` asked of the database at `path`, opened read-only. No database: nothing waits.
fn answer_from_state(path: &Path, waits: impl Fn(&crate::state_db::StateDb) -> rusqlite::Result<bool>) -> Uploads {
    use crate::state_db::{ReadOnlyOpenError, StateDb};
    let db = match StateDb::open_read_only(path) {
        Ok(db) => db,
        Err(ReadOnlyOpenError::NotFound) => return Uploads::AllUploaded,
        Err(_) => return Uploads::NotKnown,
    };
    match waits(&db) {
        Ok(true) => Uploads::MayNotBeUploaded,
        Ok(false) => Uploads::AllUploaded,
        Err(_) => Uploads::NotKnown,
    }
}

/// What the folder says: a file with bytes here that Windows does not hold as in sync (made or changed here and not
/// sent), also when only a part of it is here. Links are not followed, an untouched cloud-only file is on the server. Windows' and Office's own small files do not count;
/// other names the app never uploads (`.part`, `.tmp`, `name~`) do: such a file is only here.
/// Stops at the first one, and at `deadline`.
fn uploads_in_folder(root: &Path, deadline: Instant) -> Uploads {
    use crate::engine_bridge::LocalEntry;
    let mut answer = Uploads::AllUploaded;
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                answer = Uploads::NotKnown;
                continue;
            }
        };
        for entry in entries {
            if Instant::now() >= deadline {
                return Uploads::NotKnown;
            }
            // The attributes come with the listing: nothing is opened for them.
            let Ok((entry, metadata)) = entry.and_then(|entry| entry.metadata().map(|metadata| (entry, metadata)))
            else {
                answer = Uploads::NotKnown;
                continue;
            };
            match entry_action(metadata.is_dir(), metadata.file_type().is_symlink(), metadata.file_attributes()) {
                EntryAction::Leave => {}
                // Changed here before all of it was downloaded: Windows still calls it cloud-only.
                EntryAction::RemoveCloudOnly => match super::placeholders::placeholder_local_entry(&entry.path()) {
                    LocalEntry::InSync | LocalEntry::NothingLocal => {}
                    LocalEntry::WhollyLocal | LocalEntry::PartlyLocal => return Uploads::MayNotBeUploaded,
                    LocalEntry::Unreadable => answer = Uploads::NotKnown,
                },
                EntryAction::Revert if metadata.is_dir() => folders.push(entry.path()),
                EntryAction::Revert => {
                    let system = crate::engine_bridge::is_system_file_name(&entry.file_name().to_string_lossy());
                    if !system && super::placeholders::placeholder_in_sync(&entry.path()) != Some(true) {
                        return Uploads::MayNotBeUploaded;
                    }
                }
            }
        }
    }
    answer
}

/// Every sync folder of `identity`: the registered ones and the settings' own.
fn our_roots(identity: &'static EngineIdentity) -> Vec<PathBuf> {
    let config_root = crate::config::DesktopConfig::load_for(identity)
        .ok()
        .and_then(|config| config.sync_root);
    roots_to_tear_down(identity.cloud_files_provider_name(), &shell_roots(), config_root.as_deref())
}

/// Where Windows has the known folders (Desktop, Documents, …) now.
fn known_folders() -> Vec<PathBuf> {
    crate::known_folder::KNOWN_FOLDERS
        .iter()
        .filter_map(|folder| crate::known_folder::resolve_known_folder_current(folder.key))
        .collect()
}

/// The uninstall: every sync folder of `identity`, torn down per `choice`. The app must not be running.
pub fn uninstall(identity: &'static EngineIdentity, choice: SyncFolderChoice) -> TeardownReport {
    let roots = our_roots(identity);
    let known = known_folders();
    let mut report = TeardownReport::default();
    for root in roots {
        tear_down_root(
            &root,
            choice,
            &known,
            // A folder no longer registered is fine; one registered to another provider is refused (never ours).
            |root| crate::sync_root_owner::check(identity, root).map_err(|refusal| anyhow::anyhow!(refusal)),
            |root| super::unregister_shell_sync_root(identity, root),
            super::unregister_any_sync_root,
            &mut report,
        );
    }
    tracing::info!(?report, "uninstall: sync folders torn down");
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_cf::placeholders::{
        convert_to_in_sync_placeholder, create_placeholder,
    };

    /// Whether Windows holds a placeholder at `path` (read through `CfGetPlaceholderInfo`: a placeholder wholly on
    /// disk hides its reparse bit from the attributes).
    fn is_cloud_placeholder(path: &Path) -> bool {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)
            .unwrap();
        crate::windows_cf::placeholders::read_standard_info(windows::Win32::Foundation::HANDLE(file.as_raw_handle()))
            .unwrap()
            .is_some()
    }
    use crate::windows_cf::{HYDRATION_POLICY, QA_PROVIDER, register_sync_root_with, registered_provider_name};

    const REPARSE: u32 = 0x400;
    const RECALL: u32 = 0x0040_0000;

    #[test]
    fn registration_teardown_keeps_what_is_here_and_removes_what_is_not() {
        assert_eq!(entry_action(false, false, 0x20), EntryAction::Revert, "tried; a plain file answers no");
        assert_eq!(entry_action(false, false, REPARSE), EntryAction::Revert, "downloaded");
        assert_eq!(entry_action(false, false, RECALL), EntryAction::RemoveCloudOnly, "cloud-only, disguised");
        assert_eq!(entry_action(false, false, REPARSE | RECALL), EntryAction::RemoveCloudOnly);
        assert_eq!(entry_action(true, false, REPARSE | RECALL), EntryAction::Revert, "a folder is never removed");
        assert_eq!(entry_action(true, true, REPARSE), EntryAction::Leave, "a junction is not followed");
        assert_eq!(entry_action(false, true, REPARSE | RECALL), EntryAction::Leave, "a symlink");
    }

    #[test]
    fn registration_teardown_finds_only_this_providers_roots_once() {
        let shell = vec![
            ("Beebeeb!00aa".to_string(), PathBuf::from(r"C:\Users\a\Beebeeb")),
            ("BeebeebTest!00bb".to_string(), PathBuf::from(r"C:\Users\a\Beebeeb Test")),
            ("OneDrive!S-1!Personal".to_string(), PathBuf::from(r"C:\Users\a\OneDrive")),
        ];
        assert_eq!(
            roots_to_tear_down("Beebeeb", &shell, Some(Path::new(r"c:\users\a\beebeeb"))),
            vec![PathBuf::from(r"C:\Users\a\Beebeeb")]
        );
        assert_eq!(
            roots_to_tear_down("BeebeebTest", &shell, None),
            vec![PathBuf::from(r"C:\Users\a\Beebeeb Test")]
        );
        assert_eq!(
            roots_to_tear_down("Beebeeb", &[], Some(Path::new(r"D:\Sync"))),
            vec![PathBuf::from(r"D:\Sync")]
        );
    }

    #[test]
    fn registration_teardown_never_removes_a_folder_holding_a_known_folder() {
        let root = Path::new(r"C:\Users\a\Beebeeb");
        assert!(remove_would_take_known_folder(root, &[PathBuf::from(r"c:\users\a\beebeeb\Documents")]));
        assert!(!remove_would_take_known_folder(root, &[PathBuf::from(r"C:\Users\a\Documents")]));
        assert!(!remove_would_take_known_folder(root, &[PathBuf::from(r"C:\Users\a\Beebeeb Docs")]));
    }

    /// A QA sync root with a downloaded file in a downloaded folder, a cloud-only file and a file made here.
    struct QaRoot {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    impl QaRoot {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("qa-root");
            std::fs::create_dir(&root).unwrap();
            register_sync_root_with(&root, &QA_PROVIDER, HYDRATION_POLICY).unwrap();
            std::fs::create_dir(root.join("folder")).unwrap();
            let downloaded = root.join("folder").join("downloaded.txt");
            std::fs::write(&downloaded, b"kept bytes").unwrap();
            convert_to_in_sync_placeholder(&downloaded, "f-1").unwrap();
            // Cloud-only: minted with no bytes (no provider is connected, so nothing can fetch it).
            assert!(create_placeholder(&root, "f-2", "cloud.bin", 4096, 0, false).unwrap());
            std::fs::write(root.join("made-here.txt"), b"never sent").unwrap();
            assert!(is_cloud_placeholder(&root.join("folder").join("downloaded.txt")));
            assert!(is_cloud_placeholder(&root.join("cloud.bin")));
            Self { _dir: dir, root }
        }
    }

    impl Drop for QaRoot {
        fn drop(&mut self) {
            let _ = crate::windows_cf::unregister_any_sync_root(&self.root);
        }
    }

    fn not_registered(root: &Path) -> bool {
        registered_provider_name(root).is_err()
    }

    #[test]
    fn registration_teardown_keep_leaves_downloaded_files_as_plain_files() {
        let qa = QaRoot::new();
        let mut report = TeardownReport::default();
        tear_down_root(
            &qa.root,
            SyncFolderChoice::KeepDownloaded,
            &[],
            |_| Ok(()),
            |_| Ok(()),
            crate::windows_cf::unregister_any_sync_root,
            &mut report,
        );
        assert_eq!(report.failures, 0, "{report:?}");
        assert!(not_registered(&qa.root), "the sync root is gone");
        let downloaded = qa.root.join("folder").join("downloaded.txt");
        assert!(!is_cloud_placeholder(&downloaded), "a plain file now");
        assert_eq!(std::fs::read(&downloaded).unwrap(), b"kept bytes");
        assert!(!qa.root.join("cloud.bin").exists(), "the cloud-only file is gone");
        assert_eq!(std::fs::read(qa.root.join("made-here.txt")).unwrap(), b"never sent");
        assert_eq!(report.cloud_only_removed, 1);
        assert!(report.kept >= 1, "{report:?}");
    }

    #[test]
    fn registration_teardown_remove_deletes_the_folder() {
        let qa = QaRoot::new();
        let mut report = TeardownReport::default();
        tear_down_root(
            &qa.root,
            SyncFolderChoice::Remove,
            &[],
            |_| Ok(()),
            |_| Ok(()),
            crate::windows_cf::unregister_any_sync_root,
            &mut report,
        );
        assert_eq!(report.failures, 0, "{report:?}");
        assert!(!qa.root.exists(), "the folder is gone");
        assert_eq!(report.folders_removed, 1);
    }

    #[test]
    fn registration_teardown_remove_with_a_known_folder_inside_keeps_instead() {
        let qa = QaRoot::new();
        let mut report = TeardownReport::default();
        tear_down_root(
            &qa.root,
            SyncFolderChoice::Remove,
            &[qa.root.join("folder")],
            |_| Ok(()),
            |_| Ok(()),
            crate::windows_cf::unregister_any_sync_root,
            &mut report,
        );
        assert_eq!(report.remove_refused, 1);
        assert!(qa.root.join("folder").join("downloaded.txt").exists());
        assert!(not_registered(&qa.root));
    }

    #[test]
    fn registration_teardown_leaves_a_folder_that_is_not_ours_untouched() {
        for choice in [SyncFolderChoice::KeepDownloaded, SyncFolderChoice::Remove] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("Other");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("theirs.txt"), b"theirs").unwrap();
            let mut report = TeardownReport::default();
            tear_down_root(
                &root,
                choice,
                &[],
                |_| Err(anyhow::anyhow!("registered to another provider")),
                |_| panic!("must not unregister the shell root"),
                |_| panic!("must not unregister the cloud root"),
                &mut report,
            );
            assert_eq!(report.failures, 1, "{report:?}");
            assert_eq!(report.folders_removed, 0);
            assert_eq!(std::fs::read(root.join("theirs.txt")).unwrap(), b"theirs");
        }
    }

    #[test]
    fn registration_teardown_remove_keeps_the_folder_when_unregister_fails() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Mine");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        let mut report = TeardownReport::default();
        tear_down_root(
            &root,
            SyncFolderChoice::Remove,
            &[],
            |_| Ok(()),
            |_| Ok(()),
            |_| Err(anyhow::anyhow!("refused")),
            &mut report,
        );
        assert_eq!(report.failures, 1, "{report:?}");
        assert!(root.join("a.txt").exists());
    }

    use crate::state_db::OperationKind;

    fn operation(id: &str, kind: OperationKind) -> crate::state_db::PendingOperation {
        crate::state_db::PendingOperation {
            op_id: id.into(),
            kind,
            file_id: Some(format!("file-{id}")),
            parent_id: None,
            target_path: Some("Docs/a.txt".into()),
            metadata_json: None,
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 5,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    /// Unticking "Keep downloaded files" deletes the folder: a file made here and never sent is lost with it. Mutant:
    /// answer `AllUploaded` always.
    #[test]
    fn registration_teardown_uploads_sees_a_file_made_here_and_an_edit() {
        let qa = QaRoot::new();
        assert_eq!(uploads_in_folder(&qa.root, soon()), Uploads::MayNotBeUploaded, "made here, never sent");
        std::fs::remove_file(qa.root.join("made-here.txt")).unwrap();
        assert_eq!(uploads_in_folder(&qa.root, soon()), Uploads::AllUploaded, "one downloaded, one cloud-only");
        std::fs::write(qa.root.join("~$draft.docx"), b"a lock file").unwrap();
        assert_eq!(uploads_in_folder(&qa.root, soon()), Uploads::AllUploaded, "Office's own lock file");
        // Windows clears the in-sync mark on a write; the platform does it here too, no provider is needed.
        let downloaded = qa.root.join("folder").join("downloaded.txt");
        std::fs::write(&downloaded, b"changed bytes").unwrap();
        assert_eq!(uploads_in_folder(&qa.root, soon()), Uploads::MayNotBeUploaded, "changed here, not sent");
        assert!(is_cloud_placeholder(&qa.root.join("cloud.bin")), "nothing was fetched or changed");
    }

    #[test]
    fn registration_teardown_uploads_says_not_known_when_the_time_is_up() {
        let qa = QaRoot::new();
        assert_eq!(uploads_in_folder(&qa.root, Instant::now()), Uploads::NotKnown);
        assert_eq!(uploads_in_folder(&qa.root.join("not there"), soon()), Uploads::AllUploaded);
    }

    #[test]
    fn registration_teardown_uploads_reads_the_local_state() {
        use crate::state_db::StateDb;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(crate::state_paths::STATE_DB_FILENAME);
        assert_eq!(uploads_in_state(&path), Uploads::AllUploaded, "no local state");
        std::fs::write(&path, b"not a database, and long enough to be read as one").unwrap();
        assert_eq!(uploads_in_state(&path), Uploads::NotKnown);
        std::fs::remove_file(&path).unwrap();

        let db = StateDb::open(&path).unwrap();
        assert_eq!(uploads_in_state(&path), Uploads::AllUploaded);
        db.enqueue_operation(&operation("a", OperationKind::RenameFile)).unwrap();
        assert_eq!(uploads_in_state(&path), Uploads::AllUploaded, "a rename loses no bytes");
        db.enqueue_operation(&operation("b", OperationKind::UploadVersion)).unwrap();
        assert_eq!(uploads_in_state(&path), Uploads::MayNotBeUploaded, "an edit waits");
    }

    #[test]
    fn registration_teardown_uploads_does_not_trust_a_mark_still_to_be_made() {
        use crate::state_db::StateDb;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(crate::state_paths::STATE_DB_FILENAME);
        let db = StateDb::open(&path).unwrap();
        db.put_unknown_orphan("Docs/a.txt", "f-1", false).unwrap();
        assert_eq!(uploads_in_state(&path), Uploads::AllUploaded);
        db.put_unknown_orphan("Docs/a.txt", "f-1", true).unwrap();
        assert_eq!(uploads_in_state(&path), Uploads::MayNotBeUploaded);
    }
}
