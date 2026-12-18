//! win-34: a test that registers a temp sync root through the shared paths leaves no registration behind
//! when its scope ends.

use std::time::{Duration, Instant};

use windows::core::HSTRING;

use crate::windows_cf::{register_shell_sync_root_as, register_test_sync_root, shell_sync_root_id_as, QA_PROVIDER};

/// Is the `SyncRootManager\<id>` key there, in HKLM or HKCU? (What reg.exe sees; the WinRT lookup by this
/// Id failed right after a successful Register on the build VM, so it proves nothing.)
fn shell_registered(id: &str) -> bool {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    };
    let key = HSTRING::from(format!(
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer\\SyncRootManager\\{id}"
    ));
    [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER].into_iter().any(|hive| unsafe {
        let mut handle = HKEY::default();
        let found = RegOpenKeyExW(hive, &key, 0, KEY_READ, &mut handle) == ERROR_SUCCESS;
        if found {
            let _ = RegCloseKey(handle);
        }
        found
    })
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
