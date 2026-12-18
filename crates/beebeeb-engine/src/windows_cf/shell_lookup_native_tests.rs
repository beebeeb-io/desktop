//! win-38: the "keep the existing registration" guard must find a root right after Register.
//! Windows-native, on a QA temp root (QA_PROVIDER); the ledger removes the registration with the folder.

use windows::core::{Interface, HSTRING};
use windows::Storage::Provider::StorageProviderSyncRootManager;
use windows::Storage::{IStorageFolder, StorageFolder};

use crate::windows_cf::{register_shell_sync_root_as, register_test_sync_root, shell_sync_root_id_as, QA_PROVIDER};

#[test]
fn the_guard_finds_a_root_right_after_register() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    register_test_sync_root(&root).unwrap();
    register_shell_sync_root_as(&root, &QA_PROVIDER).unwrap();
    let id = shell_sync_root_id_as(&root, QA_PROVIDER.name);
    let by_id = StorageProviderSyncRootManager::GetSyncRootInformationForId(&HSTRING::from(id.as_str()));
    println!(
        "win38 by id {id}: {:?}",
        by_id
            .as_ref()
            .map(|i| i.Id().map(|h| h.to_string_lossy()))
            .map_err(|e| e.to_string())
    );
    let folder = StorageFolder::GetFolderFromPathAsync(&HSTRING::from(&*root.to_string_lossy()))
        .unwrap()
        .get()
        .unwrap();
    let by_folder =
        StorageProviderSyncRootManager::GetSyncRootInformationForFolder(&folder.cast::<IStorageFolder>().unwrap());
    println!(
        "win38 by folder: {:?}",
        by_folder
            .as_ref()
            .map(|i| (
                i.Id().map(|h| h.to_string_lossy()),
                i.Version().map(|h| h.to_string_lossy())
            ))
            .map_err(|e| e.to_string())
    );
    if let Ok(all) = StorageProviderSyncRootManager::GetCurrentSyncRoots() {
        for r in all {
            if let Ok(i) = r.Id() {
                let s = i.to_string_lossy();
                let again = StorageProviderSyncRootManager::GetSyncRootInformationForId(&i)
                    .map(|_| ())
                    .map_err(|e| e.code().0);
                println!("win38 current root: {s} lookup-by-its-own-id {again:?}");
            }
        }
    }
    let out = std::process::Command::new("reg")
        .args([
            "query",
            &format!("HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer\\SyncRootManager\\{id}"),
        ])
        .output()
        .unwrap();
    println!("win38 reg: {}", String::from_utf8_lossy(&out.stdout));
    let who = std::process::Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .unwrap();
    println!("win38 whoami: {}", String::from_utf8_lossy(&who.stdout));
    assert!(
        super::existing_shell_registration(&root, &QA_PROVIDER).is_some(),
        "the guard must find the registration right after Register"
    );
}
