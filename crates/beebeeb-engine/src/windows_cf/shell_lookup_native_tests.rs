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
    let again = register_shell_sync_root_inner(&root, &newer, true, existing_shell_registration(&root, &QA_PROVIDER));
    let id = shell_sync_root_id_as(&root, QA_PROVIDER.name);
    let after = StorageProviderSyncRootManager::GetSyncRootInformationForId(&HSTRING::from(id.as_str()))
        .and_then(|i| i.Version())
        .map(|v| v.to_string_lossy());
    println!("win38-record: Register over existing Id with version 9.9.9: {again:?}; version afterwards {after:?}");
}

/// What Register over an existing Id costs: no placeholder, no pin (a cloud-only and a pinned one before
/// and after, read without fetching anything).
#[test]
fn win38_register_over_costs_no_placeholder_and_no_pin() {
    use crate::windows_cf::placeholders;
    use std::os::windows::fs::MetadataExt;
    let dir = visible_root();
    let root = dir.path().to_path_buf();
    register_test_sync_root(&root).unwrap();
    register_shell_sync_root_as(&root, &QA_PROVIDER).unwrap();
    for (id, name) in [("qa-w38-a", "a.bin"), ("qa-w38-b", "b.bin")] {
        assert!(placeholders::create_placeholder(&root, id, name, 1 << 20, 1_700_000_000, false).unwrap());
    }
    // The pin is the PINNED file attribute; `set_pin_state` needs a connected root.
    let pinned = std::process::Command::new("attrib")
        .arg("+P")
        .arg(root.join("b.bin"))
        .status()
        .unwrap();
    assert!(pinned.success());
    let census = || -> Vec<String> {
        ["a.bin", "b.bin"]
            .iter()
            .map(|n| {
                let p = root.join(n);
                let attrs = std::fs::symlink_metadata(&p).map(|m| m.file_attributes()).unwrap_or(0);
                format!("{n} attrs={attrs:#x} {:?}", placeholders::platform_view(&p))
            })
            .collect()
    };
    let before = census();
    let newer = SyncProvider {
        version: "9.9.9",
        ..QA_PROVIDER
    };
    register_shell_sync_root_inner(&root, &newer, true, existing_shell_registration(&root, &QA_PROVIDER)).unwrap();
    let after = census();
    println!("win38-record: before {before:?}\nwin38-record: after  {after:?}");
    assert_eq!(
        before, after,
        "Register over an existing Id must change no placeholder and no pin"
    );
}

/// The app's start: the version is read BEFORE the Win32 registration (which rewrites it), then the Explorer
/// step compares it. A different version updates the registration in place; the same one keeps it.
#[test]
fn win38_a_version_seen_before_the_win32_update_decides() {
    use crate::windows_cf::{register_sync_root_with, HYDRATION_POLICY};
    let dir = visible_root();
    let root = dir.path().to_path_buf();
    let older = SyncProvider {
        version: "0.0.1",
        ..QA_PROVIDER
    };
    register_sync_root_with(&root, &older, HYDRATION_POLICY).unwrap();
    register_shell_sync_root_as(&root, &older).unwrap();
    let seen = existing_shell_registration(&root, &QA_PROVIDER);
    assert_eq!(seen, Some(Some("0.0.1".to_string())));
    // The Win32 UPDATE of the new build's start: afterwards the Explorer lookup already says the new version.
    register_sync_root_with(&root, &QA_PROVIDER, HYDRATION_POLICY).unwrap();
    let after_win32 = existing_shell_registration(&root, &QA_PROVIDER);
    println!("win38-record: version read after the Win32 UPDATE: {after_win32:?}");
    // The Explorer step with what was seen before: updates, no Unregister.
    register_shell_sync_root_inner(&root, &QA_PROVIDER, false, seen).unwrap();
    assert_eq!(
        existing_shell_registration(&root, &QA_PROVIDER),
        Some(Some(PROVIDER_VERSION.to_string()))
    );
}
