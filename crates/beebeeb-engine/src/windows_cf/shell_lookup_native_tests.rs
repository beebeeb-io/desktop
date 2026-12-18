//! win-38: the "keep the existing registration" guard must find a root right after Register.
//! Windows-native, on QA temp roots (QA_PROVIDER); the ledger removes each registration with its folder.

use windows::core::HSTRING;
use windows::Storage::Provider::StorageProviderSyncRootManager;

use crate::windows_cf::{
    existing_shell_registration, register_shell_sync_root_as, register_shell_sync_root_inner, register_test_sync_root,
    shell_sync_root_id_as, SyncProvider, PROVIDER_VERSION, QA_PROVIDER,
};

/// A QA root in a visible folder (the profile), as the app's sync folder is. The default temp dir is inside
/// the hidden `AppData`, where the WinRT lookup fails (UNABLE_TO_MASK_PATH).
fn visible_root() -> tempfile::TempDir {
    let home = std::env::var("USERPROFILE").expect("USERPROFILE");
    tempfile::Builder::new().prefix("bb-w38-").tempdir_in(home).unwrap()
}

#[test]
fn the_guard_finds_a_root_right_after_register() {
    let dir = visible_root();
    let root = dir.path().to_path_buf();
    register_test_sync_root(&root).unwrap();
    register_shell_sync_root_as(&root, &QA_PROVIDER).unwrap();
    assert_eq!(
        existing_shell_registration(&root, &QA_PROVIDER),
        Some(Some(PROVIDER_VERSION.to_string())),
        "the guard must find the registration, with its version, right after Register"
    );
}

#[test]
fn the_guard_finds_a_root_below_a_hidden_folder() {
    let dir = tempfile::tempdir().unwrap(); // under %TEMP%, inside the hidden AppData
    let root = dir.path().to_path_buf();
    register_test_sync_root(&root).unwrap();
    register_shell_sync_root_as(&root, &QA_PROVIDER).unwrap();
    assert!(
        existing_shell_registration(&root, &QA_PROVIDER).is_some(),
        "a registered root below a hidden folder is found by its key"
    );
    let other = tempfile::tempdir().unwrap();
    assert_eq!(
        existing_shell_registration(other.path(), &QA_PROVIDER),
        None,
        "a root with no registration is not found"
    );
}

/// The measurement (not asserted): what Register does over an existing Id with another version.
#[test]
fn win38_record_register_over_an_existing_id() {
    let dir = visible_root();
    let root = dir.path().to_path_buf();
    register_test_sync_root(&root).unwrap();
    register_shell_sync_root_as(&root, &QA_PROVIDER).unwrap();
    let newer = SyncProvider {
        version: "9.9.9",
        ..QA_PROVIDER
    };
    let again = register_shell_sync_root_inner(&root, &newer, true);
    let id = shell_sync_root_id_as(&root, QA_PROVIDER.name);
    let after = StorageProviderSyncRootManager::GetSyncRootInformationForId(&HSTRING::from(id.as_str()))
        .and_then(|i| i.Version())
        .map(|v| v.to_string_lossy());
    println!("win38-record: Register over existing Id with version 9.9.9: {again:?}; version afterwards {after:?}");
}
