//! win-34: a test that registers a temp sync root through the shared paths leaves no registration behind
//! when its scope ends.

use std::time::{Duration, Instant};

use windows::core::HSTRING;
use windows::Storage::Provider::StorageProviderSyncRootManager;

use crate::windows_cf::{register_shell_sync_root_as, register_test_sync_root, shell_sync_root_id_as, QA_PROVIDER};

fn shell_registered(id: &str) -> bool {
    StorageProviderSyncRootManager::GetSyncRootInformationForId(&HSTRING::from(id)).is_ok()
}

#[test]
fn registrations_end_with_the_temp_folder() {
    let id;
    let root;
    {
        let dir = tempfile::tempdir().unwrap();
        root = dir.path().to_path_buf();
        register_test_sync_root(&root).unwrap();
        register_shell_sync_root_as(&root, &QA_PROVIDER).unwrap();
        id = shell_sync_root_id_as(&root, QA_PROVIDER.name);
        assert!(
            shell_registered(&id),
            "the Explorer registration exists while the test runs"
        );
        assert!(crate::windows_cf::registered_provider_name(&root).is_ok());
    } // the temp folder goes here: the test's scope is over
    let deadline = Instant::now() + Duration::from_secs(10);
    while shell_registered(&id) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(
        !shell_registered(&id),
        "the Explorer registration {id} outlived its test"
    );
    assert!(
        crate::windows_cf::registered_provider_name(&root).is_err(),
        "the Win32 registration outlived its test"
    );
}
